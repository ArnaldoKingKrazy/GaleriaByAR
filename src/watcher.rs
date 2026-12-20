//! Vigilancia de cambios en las carpetas registradas mediante `inotify`.
//!
//! Los eventos se agrupan por ruta y se publican en un canal de Tokio; el
//! frontend los consume en `/api/events` y refresca solo la vista afectada.
//! Si el sistema de archivos no soporta inotify, la aplicación sigue
//! funcionando sin actualización automática.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use tokio::sync::broadcast;
use walkdir::WalkDir;

const EVENT_MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// Capacidad del canal de eventos: si el cliente se atrasa recibe un aviso
/// de desbordamiento y refresca la vista completa.
const CHANNEL_CAPACITY: usize = 64;

struct Inner {
    fd: RawFd,
    by_path: HashMap<PathBuf, i32>,
    by_wd: HashMap<i32, PathBuf>,
}

/// Vigila de forma recursiva las carpetas registradas.
pub struct FolderWatcher {
    inner: Arc<Mutex<Inner>>,
    tx: broadcast::Sender<Vec<PathBuf>>,
    include_hidden: Arc<AtomicBool>,
}

impl FolderWatcher {
    /// Crea el vigilante indicando si se incluyen archivos ocultos.
    pub fn with_hidden(roots: &[PathBuf], include_hidden: bool) -> io::Result<Self> {
        let include_hidden = Arc::new(AtomicBool::new(include_hidden));
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let inner = Arc::new(Mutex::new(Inner {
            fd,
            by_path: HashMap::new(),
            by_wd: HashMap::new(),
        }));
        {
            let mut guard = inner.lock().unwrap_or_else(|poison| poison.into_inner());
            for root in roots {
                add_recursive(&mut guard, root, include_hidden.load(Ordering::SeqCst));
            }
        }

        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let reader_inner = Arc::clone(&inner);
        let reader_tx = tx.clone();
        let reader_hidden = Arc::clone(&include_hidden);
        thread::Builder::new()
            .name("inotify-watcher".to_string())
            .spawn(move || read_events(reader_inner, reader_tx, reader_hidden))?;

        Ok(Self {
            inner,
            tx,
            include_hidden,
        })
    }

    /// Cambia el tratamiento de archivos ocultos (se aplica al momento).
    pub fn set_include_hidden(&self, value: bool) {
        self.include_hidden.store(value, Ordering::SeqCst);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Vec<PathBuf>> {
        self.tx.subscribe()
    }

    /// Ajusta las carpetas vigiladas a la lista registrada actual.
    pub fn sync_roots(&self, roots: &[PathBuf]) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let watched: Vec<PathBuf> = guard.by_path.keys().cloned().collect();
        let stale: Vec<PathBuf> = watched
            .into_iter()
            .filter(|path| !roots.iter().any(|root| path.starts_with(root)))
            .collect();
        for path in stale {
            remove_watch(&mut guard, &path);
        }
        let include_hidden = self.include_hidden.load(Ordering::SeqCst);
        for root in roots {
            if !guard.by_path.contains_key(root) {
                add_recursive(&mut guard, root, include_hidden);
            }
        }
    }
}

fn add_recursive(inner: &mut Inner, root: &Path, include_hidden: bool) {
    for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_dir() {
            continue;
        }
        if entry.depth() > 0
            && !include_hidden
            && entry.file_name().to_string_lossy().starts_with('.')
        {
            continue;
        }
        add_watch(inner, entry.path());
    }
}

fn add_watch(inner: &mut Inner, path: &Path) -> Option<i32> {
    if let Some(wd) = inner.by_path.get(path) {
        return Some(*wd);
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let wd = unsafe { libc::inotify_add_watch(inner.fd, c_path.as_ptr(), EVENT_MASK) };
    if wd < 0 {
        return None;
    }
    inner.by_path.insert(path.to_path_buf(), wd);
    inner.by_wd.insert(wd, path.to_path_buf());
    Some(wd)
}

fn remove_watch(inner: &mut Inner, path: &Path) {
    if let Some(wd) = inner.by_path.remove(path) {
        unsafe {
            libc::inotify_rm_watch(inner.fd, wd);
        }
        inner.by_wd.remove(&wd);
    }
}

fn read_events(
    inner: Arc<Mutex<Inner>>,
    tx: broadcast::Sender<Vec<PathBuf>>,
    include_hidden: Arc<AtomicBool>,
) {
    let fd = {
        let guard = inner.lock().unwrap_or_else(|poison| poison.into_inner());
        guard.fd
    };
    // Buffer alineado a 8 bytes para interpretar `inotify_event` sin casts
    // desalineados.
    let mut buffer = [0u64; 8192];
    loop {
        let count = unsafe {
            libc::read(
                fd,
                buffer.as_mut_ptr().cast::<libc::c_void>(),
                std::mem::size_of_val(&buffer),
            )
        };
        if count < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let count = count as usize;
        let mut offset = 0usize;
        let mut changed: HashSet<PathBuf> = HashSet::new();
        let mut overflow = false;
        while offset + std::mem::size_of::<libc::inotify_event>() <= count {
            let event = unsafe {
                &*((buffer.as_ptr() as *const u8).add(offset) as *const libc::inotify_event)
            };
            let name_len = event.len as usize;
            offset += std::mem::size_of::<libc::inotify_event>() + name_len;

            if event.mask & libc::IN_Q_OVERFLOW != 0 {
                overflow = true;
                continue;
            }

            let mut guard = inner.lock().unwrap_or_else(|poison| poison.into_inner());
            let Some(base) = guard.by_wd.get(&event.wd).cloned() else {
                continue;
            };
            if event.mask & libc::IN_IGNORED != 0 {
                guard.by_wd.remove(&event.wd);
                guard.by_path.remove(&base);
                continue;
            }

            let name_ptr = unsafe {
                (event as *const libc::inotify_event)
                    .cast::<u8>()
                    .add(std::mem::size_of::<libc::inotify_event>())
            };
            let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
            let name_len = name_bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(name_bytes.len());
            let name = OsStr::from_bytes(&name_bytes[..name_len]);
            // Los archivos ocultos (incluidas las copias .visor-bak) se ignoran
            // salvo que la preferencia los incluya.
            if !name.is_empty()
                && name.to_string_lossy().starts_with('.')
                && !include_hidden.load(Ordering::SeqCst)
            {
                continue;
            }
            let path = if name.is_empty() {
                base.clone()
            } else {
                base.join(name)
            };
            changed.insert(path.clone());
            // Una carpeta nueva se empieza a vigilar al momento.
            if event.mask & libc::IN_ISDIR != 0
                && event.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0
            {
                add_recursive(&mut guard, &path, include_hidden.load(Ordering::SeqCst));
            }
        }
        if overflow {
            // Lista vacía = el cliente debe refrescar la vista completa.
            changed.clear();
        }
        if overflow || !changed.is_empty() {
            let _ = tx.send(changed.into_iter().collect());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn drain(receiver: &mut broadcast::Receiver<Vec<PathBuf>>) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        while let Ok(batch) = receiver.try_recv() {
            paths.extend(batch);
        }
        paths
    }

    #[tokio::test]
    async fn reports_created_files_and_new_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        std::fs::create_dir_all(&root).unwrap();
        let watcher = FolderWatcher::with_hidden(std::slice::from_ref(&root), false).unwrap();
        let mut receiver = watcher.subscribe();

        std::fs::write(root.join("nueva.png"), b"x").unwrap();
        let batch = timeout(Duration::from_secs(5), receiver.recv())
            .await
            .expect("debe llegar un evento")
            .unwrap();
        assert!(
            batch.iter().any(|path| path.ends_with("nueva.png")),
            "{batch:?}"
        );

        // Una subcarpeta nueva se vigila también.
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let _ = timeout(Duration::from_secs(5), receiver.recv()).await;
        std::fs::write(sub.join("dentro.png"), b"y").unwrap();
        let mut found = false;
        for _ in 0..5 {
            let Ok(Ok(batch)) = timeout(Duration::from_secs(5), receiver.recv()).await else {
                break;
            };
            if batch.iter().any(|path| path.ends_with("dentro.png")) {
                found = true;
                break;
            }
        }
        assert!(
            found,
            "los archivos de una subcarpeta nueva deben reportarse"
        );

        // Los archivos ocultos no generan eventos.
        drain(&mut receiver);
        std::fs::write(root.join(".oculto.png"), b"z").unwrap();
        assert!(
            timeout(Duration::from_millis(600), receiver.recv())
                .await
                .is_err(),
            "los archivos ocultos deben ignorarse"
        );
    }
}
