//! Escaneo de carpetas con `walkdir`, lectura de dimensiones y fecha EXIF.
//!
//! Los resultados se cachean en memoria por ruta y se invalidan solos cuando
//! cambian el tamaño o la fecha de modificación del archivo. La caché de
//! miniaturas en disco vive en `thumbs.rs`.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, LocalResult, NaiveDateTime, TimeZone, Utc};
use exif::{Exif, In, Tag, Value};
use image::ImageReader;
use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

use crate::albums::PhotoRef;
use crate::media;
use crate::storage;

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff",
];

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "webm", "ogv", "ogg", "mov", "mkv", "avi", "3gp",
];

const IGNORED_NAMES: &[&str] = &[
    "node_modules",
    "__pycache__",
    "@eaDir",
    "#recycle",
    "lost+found",
    "System Volume Information",
    "$RECYCLE.BIN",
];

/// Foto lista para enviar al frontend.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Photo {
    /// Identificador estable derivado de la ruta (no cambia al reiniciar).
    pub id: String,
    /// Ruta absoluta exacta del archivo original.
    pub path: PathBuf,
    /// Carpeta inmediata que contiene el archivo (`path.parent()`).
    pub folder: PathBuf,
    /// Carpeta raíz registrada desde la que se descubrió la foto.
    pub root: PathBuf,
    pub filename: String,
    /// Dimensiones ya orientadas según el EXIF.
    pub width: u32,
    pub height: u32,
    /// `width / height` con orientación aplicada; `1.0` si no se pudo leer.
    pub aspect_ratio: f64,
    /// Segundos Unix de captura (EXIF) o de modificación como alternativa.
    pub taken_at: i64,
    /// Fecha local `YYYY-MM-DD` para agrupar en la cuadrícula.
    pub date: String,
    /// Modificación en milisegundos Unix; se usa para invalidar miniaturas.
    pub modified_ms: i64,
    pub size_bytes: u64,
    pub format: String,
    /// `true` si `taken_at` proviene de una fecha EXIF.
    pub has_exif_date: bool,
    /// Imagen o vídeo; determina cómo se muestra en la cuadrícula y el visor.
    #[serde(default)]
    pub kind: MediaKind,
    /// Duración del vídeo en milisegundos (solo si se pudo leer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Orientación EXIF (1–8); el frontend la usa para invalidar la
    /// miniatura al girar sin cambiar la fecha del archivo.
    #[serde(default = "default_orientation")]
    pub orientation: u16,
    /// Códec de vídeo/audio (solo vídeos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
}

fn default_orientation() -> u16 {
    1
}

/// Tipo de archivo multimedia.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    #[default]
    Image,
    Video,
}

#[derive(Clone, Debug, Default)]
pub struct ScanOutcome {
    pub photos: Vec<Photo>,
    pub warnings: Vec<String>,
}

/// Portada de una carpeta en el explorador de la vista raíz.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderCover {
    pub path: PathBuf,
    pub modified_ms: i64,
}

/// Eventos de un escaneo en streaming: primero la lista ya conocida y
/// después solo las diferencias encontradas al verificar el disco.
#[derive(Clone, Debug)]
pub(crate) enum ScanEvent {
    /// Lista servida al instante desde el índice persistente.
    Cached(Vec<Photo>),
    /// Fotos nuevas o modificadas desde el último escaneo.
    Updated(Vec<Photo>),
    /// Rutas que ya no existen o dejaron de ser válidas.
    Removed(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    size: u64,
    /// Modificación en milisegundos Unix (o `None` si no se pudo leer).
    modified: Option<i64>,
}

fn fingerprint_of(metadata: &Metadata) -> Fingerprint {
    Fingerprint {
        size: metadata.len(),
        modified: metadata.modified().ok().map(system_time_to_millis),
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedEntry {
    fingerprint: Fingerprint,
    photo: Photo,
    /// Última vez que la entrada se usó, para caducar rutas antiguas.
    #[serde(default)]
    last_seen: i64,
}

/// Índice persistente de metadatos ya inspeccionados.
#[derive(Serialize, Deserialize)]
struct PersistedIndex {
    version: u32,
    entries: HashMap<PathBuf, CachedEntry>,
}

const INDEX_VERSION: u32 = 1;
/// Límite de entradas guardadas para que el índice no crezca sin control.
const INDEX_MAX_ENTRIES: usize = 50_000;
/// Caducidad por defecto de las rutas no vistas (30 días).
#[cfg(test)]
pub const DEFAULT_INDEX_TTL_DAYS: u64 = 30;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

fn load_index(path: &Path, ttl_secs: i64) -> HashMap<PathBuf, CachedEntry> {
    let Ok(Some(index)) = storage::read_json::<PersistedIndex>(path) else {
        return HashMap::new();
    };
    if index.version != INDEX_VERSION {
        return HashMap::new();
    }
    let cutoff = now_secs().saturating_sub(ttl_secs);
    let mut entries: Vec<(PathBuf, CachedEntry)> = index
        .entries
        .into_iter()
        .filter(|(_, entry)| entry.last_seen >= cutoff)
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.1.last_seen));
    entries.truncate(INDEX_MAX_ENTRIES);
    entries.into_iter().collect()
}

/// Caché de metadatos compartida entre peticiones.
///
/// Con un archivo de índice (en el directorio de caché XDG) los metadatos
/// sobreviven al reinicio: al reabrir la aplicación solo se vuelven a
/// inspeccionar los archivos cuyo tamaño o fecha de modificación cambiaron.
#[derive(Default)]
pub struct Scanner {
    cache: RwLock<HashMap<PathBuf, CachedEntry>>,
    index_file: Option<PathBuf>,
    index_ttl_secs: i64,
    /// Patrones de archivos o carpetas excluidos de la biblioteca.
    exclusions: RwLock<Vec<String>>,
    /// Incluye archivos y subcarpetas ocultas.
    include_hidden: AtomicBool,
    dirty: AtomicBool,
}

impl Scanner {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Escáner con índice persistente en `index_file`.
    #[cfg(test)]
    pub fn with_index(index_file: PathBuf) -> Self {
        Self::with_index_ttl(index_file, DEFAULT_INDEX_TTL_DAYS)
    }

    /// Escáner con índice persistente y caducidad `ttl_days`.
    pub fn with_index_ttl(index_file: PathBuf, ttl_days: u64) -> Self {
        let index_ttl_secs =
            i64::try_from(ttl_days.saturating_mul(24 * 60 * 60)).unwrap_or(i64::MAX);
        Self {
            cache: RwLock::new(load_index(&index_file, index_ttl_secs)),
            index_file: Some(index_file),
            index_ttl_secs,
            exclusions: RwLock::new(Vec::new()),
            include_hidden: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
        }
    }

    /// Foto representativa de una carpeta: la más reciente del índice
    /// persistente o, si aún no se ha escaneado, el primer archivo multimedia
    /// directo de la carpeta. No recorre subcarpetas en el segundo caso.
    pub fn cover_for_folder(&self, folder: &Path) -> Option<FolderCover> {
        {
            let cache = self
                .cache
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(photo) = cache
                .iter()
                .filter(|(path, _)| path.starts_with(folder))
                .max_by_key(|(_, entry)| entry.photo.taken_at)
                .map(|(_, entry)| &entry.photo)
            {
                return Some(FolderCover {
                    path: photo.path.clone(),
                    modified_ms: photo.modified_ms,
                });
            }
        }

        let mut entries: Vec<_> = fs::read_dir(folder).ok()?.flatten().take(512).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() || !is_supported_media(&path) {
                continue;
            }
            return Some(FolderCover {
                modified_ms: metadata
                    .modified()
                    .ok()
                    .map(system_time_to_millis)
                    .unwrap_or_default(),
                path,
            });
        }
        None
    }

    /// Actualiza los patrones excluidos (se aplican al siguiente escaneo).
    pub fn set_exclusions(&self, patterns: Vec<String>) {
        *self
            .exclusions
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = patterns;
    }

    /// Actualiza el tratamiento de archivos ocultos para el siguiente escaneo.
    pub fn set_include_hidden(&self, value: bool) {
        self.include_hidden.store(value, Ordering::SeqCst);
    }

    pub fn include_hidden(&self) -> bool {
        self.include_hidden.load(Ordering::SeqCst)
    }

    pub fn exclusions(&self) -> Vec<String> {
        self.exclusions
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Guarda el índice si cambió. Es barato llamarlo de más: sin cambios no
    /// escribe nada.
    fn persist(&self) {
        let Some(index_file) = &self.index_file else {
            return;
        };
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let entries = self
            .cache
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let cutoff = now_secs().saturating_sub(self.index_ttl_secs);
        let mut entries: Vec<(PathBuf, CachedEntry)> = entries
            .into_iter()
            .filter(|(_, entry)| entry.last_seen >= cutoff)
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.1.last_seen));
        entries.truncate(INDEX_MAX_ENTRIES);
        let index = PersistedIndex {
            version: INDEX_VERSION,
            entries: entries.into_iter().collect(),
        };
        let _ = storage::atomic_write_json(index_file, &index);
    }

    pub async fn scan_roots(self: &Arc<Self>, roots: Vec<PathBuf>) -> ScanOutcome {
        let scanner = Arc::clone(self);
        match tokio::task::spawn_blocking(move || scanner.scan_roots_blocking(&roots)).await {
            Ok(outcome) => outcome,
            Err(error) => ScanOutcome {
                photos: Vec::new(),
                warnings: vec![format!("El escaneo falló inesperadamente: {error}")],
            },
        }
    }

    pub async fn scan_folder(self: &Arc<Self>, root: PathBuf) -> ScanOutcome {
        let scanner = Arc::clone(self);
        match tokio::task::spawn_blocking(move || scanner.scan_folder_blocking(&root)).await {
            Ok(outcome) => outcome,
            Err(error) => ScanOutcome {
                photos: Vec::new(),
                warnings: vec![format!("El escaneo falló inesperadamente: {error}")],
            },
        }
    }

    /// Entradas ya inspeccionadas que pertenecen a alguna de las raíces.
    /// Se usa para mostrar la lista al instante antes de verificar el disco.
    fn cached_for_roots(&self, roots: &[PathBuf]) -> Vec<Photo> {
        if roots.is_empty() {
            return Vec::new();
        }
        let cache = self
            .cache
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut photos: Vec<Photo> = cache
            .iter()
            .filter_map(|(path, entry)| {
                let root = roots
                    .iter()
                    .filter(|root| path.starts_with(root))
                    .max_by_key(|root| root.components().count())?;
                let mut photo = entry.photo.clone();
                photo.root = root.clone();
                Some(photo)
            })
            .collect();
        sort_photos(&mut photos);
        photos
    }

    /// Recorre las carpetas y entrega por lotes la lista cacheada y después
    /// solo las fotos nuevas o modificadas. `emit` devuelve `false` para
    /// detener el escaneo cuando el cliente ya no necesita el resultado.
    pub(crate) fn stream_scan_blocking<F>(
        &self,
        roots: &[PathBuf],
        chunk_size: usize,
        mut emit: F,
    ) -> Vec<String>
    where
        F: FnMut(ScanEvent) -> bool,
    {
        let chunk_size = chunk_size.max(1);
        let mut warnings = Vec::new();
        let mut seen = HashSet::new();
        let mut pending: Vec<(PathBuf, PathBuf, Metadata)> = Vec::with_capacity(chunk_size);

        // Solo las raíces accesibles entran en la lista cacheada y en el
        // cálculo de eliminados: una unidad desconectada no debe vaciar la vista.
        let mut available = Vec::new();
        for root in roots {
            match fs::metadata(root) {
                Ok(metadata) if metadata.is_dir() => available.push(root.clone()),
                Ok(_) => warnings.push(format!("La ruta {} no es una carpeta", root.display())),
                Err(error) => {
                    warnings.push(format!(
                        "La carpeta {} no está disponible: {error}",
                        root.display()
                    ));
                    continue;
                }
            }
        }

        let cached = self.cached_for_roots(&available);
        let cached_paths: HashSet<PathBuf> =
            cached.iter().map(|photo| photo.path.clone()).collect();
        if !cached.is_empty() && !emit(ScanEvent::Cached(cached)) {
            self.persist();
            return warnings;
        }

        let mut walk_failed = false;
        let exclusions = self.exclusions();
        let include_hidden = self.include_hidden();
        for root in &available {
            let walker = WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|entry| {
                    !is_ignored(entry, include_hidden) && !is_excluded(entry, &exclusions)
                });
            for entry in walker {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        walk_failed = true;
                        warnings.push(format!(
                            "No se pudo leer una entrada de {}: {error}",
                            root.display()
                        ));
                        continue;
                    }
                };
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                if !is_supported_media(path) {
                    continue;
                }
                if path.to_str().is_none() {
                    warnings.push(format!(
                        "Se omitió una ruta con caracteres no UTF-8 en {}",
                        root.display()
                    ));
                    continue;
                }
                if !seen.insert(path.to_path_buf()) {
                    continue;
                }
                let file_metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        warnings.push(format!("No se pudo leer {}: {error}", path.display()));
                        continue;
                    }
                };
                if !file_metadata.is_file() {
                    continue;
                }
                let unchanged = {
                    let cache = self
                        .cache
                        .read()
                        .unwrap_or_else(|poison| poison.into_inner());
                    cache
                        .get(path)
                        .is_some_and(|entry| entry.fingerprint == fingerprint_of(&file_metadata))
                };
                if unchanged {
                    continue;
                }
                pending.push((path.to_path_buf(), root.clone(), file_metadata));
                if pending.len() >= chunk_size {
                    let batch = std::mem::take(&mut pending);
                    let mut photos = self.inspect_many(batch);
                    sort_photos(&mut photos);
                    if !photos.is_empty() && !emit(ScanEvent::Updated(photos)) {
                        self.persist();
                        return warnings;
                    }
                }
            }
        }

        if !pending.is_empty() {
            let mut photos = self.inspect_many(pending);
            sort_photos(&mut photos);
            if !photos.is_empty() {
                let _ = emit(ScanEvent::Updated(photos));
            }
        }
        // Si el recorrido falló a medias no se elimina nada: es preferible
        // mostrar entradas de más que vaciar fotos válidas por un error de E/S.
        if !walk_failed {
            let removed: Vec<PathBuf> = cached_paths
                .into_iter()
                .filter(|path| !seen.contains(path))
                .collect();
            if !removed.is_empty() {
                let _ = emit(ScanEvent::Removed(removed));
            }
        }
        self.persist();
        warnings
    }

    /// Inspecciona referencias de álbum ya validadas como existentes.
    pub async fn photos_for_refs(
        self: &Arc<Self>,
        refs: Vec<PhotoRef>,
        roots: Vec<PathBuf>,
    ) -> Vec<Photo> {
        let scanner = Arc::clone(self);
        tokio::task::spawn_blocking(move || scanner.photos_for_refs_blocking(&refs, &roots))
            .await
            .unwrap_or_default()
    }

    /// Elimina entradas concretas de la caché (por ejemplo tras enviarlas a la papelera).
    pub fn invalidate(&self, paths: &[PathBuf]) {
        {
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(|poison| poison.into_inner());
            for path in paths {
                cache.remove(path);
            }
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.persist();
    }

    pub(crate) fn scan_roots_blocking(&self, roots: &[PathBuf]) -> ScanOutcome {
        let mut outcome = ScanOutcome::default();
        let mut seen = HashSet::new();

        for root in roots {
            let single = self.scan_folder_blocking(root);
            outcome.warnings.extend(single.warnings);
            for photo in single.photos {
                if seen.insert(photo.path.clone()) {
                    outcome.photos.push(photo);
                }
            }
        }

        sort_photos(&mut outcome.photos);
        self.persist();
        outcome
    }

    pub(crate) fn scan_folder_blocking(&self, root: &Path) -> ScanOutcome {
        let mut outcome = ScanOutcome::default();

        let metadata = match fs::metadata(root) {
            Ok(metadata) => metadata,
            Err(error) => {
                outcome.warnings.push(format!(
                    "La carpeta {} no está disponible: {error}",
                    root.display()
                ));
                return outcome;
            }
        };
        if !metadata.is_dir() {
            outcome
                .warnings
                .push(format!("La ruta {} no es una carpeta", root.display()));
            return outcome;
        }

        let exclusions = self.exclusions();
        let include_hidden = self.include_hidden();
        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                !is_ignored(entry, include_hidden) && !is_excluded(entry, &exclusions)
            });
        let mut pending = Vec::new();

        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    outcome.warnings.push(format!(
                        "No se pudo leer una entrada de {}: {error}",
                        root.display()
                    ));
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !is_supported_media(path) {
                continue;
            }
            if path.to_str().is_none() {
                outcome.warnings.push(format!(
                    "Se omitió una ruta con caracteres no UTF-8 en {}",
                    root.display()
                ));
                continue;
            }
            let file_metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    outcome
                        .warnings
                        .push(format!("No se pudo leer {}: {error}", path.display()));
                    continue;
                }
            };
            if !file_metadata.is_file() {
                continue;
            }
            pending.push((path.to_path_buf(), root.to_path_buf(), file_metadata));
        }

        outcome.photos = self.inspect_many(pending);
        sort_photos(&mut outcome.photos);
        self.persist();
        outcome
    }

    fn photos_for_refs_blocking(&self, refs: &[PhotoRef], roots: &[PathBuf]) -> Vec<Photo> {
        let mut pending = Vec::with_capacity(refs.len());
        for reference in refs {
            let metadata = match fs::metadata(&reference.path) {
                Ok(metadata) if metadata.is_file() => metadata,
                _ => continue,
            };
            let root =
                best_root_for(&reference.path, roots).unwrap_or_else(|| reference.folder.clone());
            pending.push((reference.path.clone(), root, metadata));
        }
        let mut photos = self.inspect_many(pending);
        sort_photos(&mut photos);
        self.persist();
        photos
    }

    /// Inspecciona un lote de archivos reutilizando la caché en memoria y
    /// repartiendo las lecturas EXIF/dimensiones/ffprobe entre varios hilos.
    fn inspect_many(&self, items: Vec<(PathBuf, PathBuf, Metadata)>) -> Vec<Photo> {
        let mut photos: Vec<Option<Photo>> = vec![None; items.len()];
        let mut pending: Vec<(usize, PathBuf, PathBuf, Metadata, Fingerprint)> = Vec::new();
        let mut hits: Vec<PathBuf> = Vec::new();

        for (index, (path, root, metadata)) in items.into_iter().enumerate() {
            let fingerprint = fingerprint_of(&metadata);
            let cached = {
                let cache = self
                    .cache
                    .read()
                    .unwrap_or_else(|poison| poison.into_inner());
                cache
                    .get(&path)
                    .filter(|entry| entry.fingerprint == fingerprint)
                    .map(|entry| {
                        let mut photo = entry.photo.clone();
                        photo.root = root.clone();
                        photo
                    })
            };
            if let Some(photo) = cached {
                hits.push(path.clone());
                photos[index] = Some(photo);
            } else {
                pending.push((index, path, root, metadata, fingerprint));
            }
        }

        if !pending.is_empty() {
            let threads = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(pending.len())
                .min(8);
            let computed: Vec<(usize, Photo)> = if threads <= 1 {
                pending
                    .iter()
                    .map(|(index, path, root, metadata, _)| {
                        (*index, inspect_photo(path, root, metadata))
                    })
                    .collect()
            } else {
                let chunk_size = pending.len().div_ceil(threads);
                std::thread::scope(|scope| {
                    let handles: Vec<_> = pending
                        .chunks(chunk_size)
                        .map(|chunk| {
                            scope.spawn(move || {
                                chunk
                                    .iter()
                                    .map(|(index, path, root, metadata, _)| {
                                        (*index, inspect_photo(path, root, metadata))
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    let mut computed = Vec::with_capacity(pending.len());
                    for handle in handles {
                        if let Ok(mut part) = handle.join() {
                            computed.append(&mut part);
                        }
                    }
                    computed
                })
            };

            let mut lookups: HashMap<usize, (PathBuf, Fingerprint)> = pending
                .into_iter()
                .map(|(index, path, _, _, fingerprint)| (index, (path, fingerprint)))
                .collect();
            let now = now_secs();
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(|poison| poison.into_inner());
            for path in hits {
                if let Some(entry) = cache.get_mut(&path) {
                    entry.last_seen = now;
                }
            }
            for (index, photo) in computed {
                if let Some((path, fingerprint)) = lookups.remove(&index) {
                    cache.insert(
                        path,
                        CachedEntry {
                            fingerprint,
                            photo: photo.clone(),
                            last_seen: now,
                        },
                    );
                }
                photos[index] = Some(photo);
            }
            self.dirty.store(true, Ordering::SeqCst);
        }

        photos.into_iter().flatten().collect()
    }
}

fn matches_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let lower = extension.to_ascii_lowercase();
            extensions.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

/// Extensiones de imagen soportadas, sin distinguir mayúsculas.
pub fn is_supported_image(path: &Path) -> bool {
    matches_extension(path, SUPPORTED_EXTENSIONS)
}

/// Extensiones de vídeo soportadas, sin distinguir mayúsculas.
pub fn is_supported_video(path: &Path) -> bool {
    matches_extension(path, VIDEO_EXTENSIONS)
}

/// Imágenes y vídeos que forman parte de la biblioteca.
pub fn is_supported_media(path: &Path) -> bool {
    is_supported_image(path) || is_supported_video(path)
}

pub fn photo_format(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// `true` si la entrada coincide con algún patrón de exclusión del usuario.
pub(crate) fn is_excluded(entry: &DirEntry, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let name = entry.file_name().to_string_lossy().into_owned();
    let path = entry.path().to_string_lossy();
    patterns.iter().any(|pattern| {
        let target = if pattern.contains('/') {
            path.as_ref()
        } else {
            name.as_str()
        };
        glob_match(pattern.trim(), target)
    })
}

/// Coincidencia sencilla con `*` (cualquier secuencia) y `?` (un carácter),
/// sin distinguir mayúsculas.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

pub(crate) fn is_ignored(entry: &DirEntry, include_hidden: bool) -> bool {
    if entry.depth() == 0 {
        return false;
    }
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.') && !include_hidden {
        return true;
    }
    if entry.file_type().is_dir()
        && IGNORED_NAMES
            .iter()
            .any(|ignored| ignored.eq_ignore_ascii_case(&name))
    {
        return true;
    }
    false
}

/// Nodo del árbol de carpetas que se muestra en la barra lateral.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderNode {
    pub name: String,
    pub path: PathBuf,
    pub children: Vec<FolderNode>,
}

/// Construye el árbol de subcarpetas visibles de una carpeta registrada.
///
/// Omite carpetas ocultas y nombres ignorados igual que el escaneo de fotos.
/// Devuelve `None` si la ruta no existe o no es una carpeta.
pub fn folder_tree(root: &Path, exclusions: &[String], include_hidden: bool) -> Option<FolderNode> {
    let metadata = fs::metadata(root).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| root.display().to_string());
    Some(FolderNode {
        name,
        path: root.to_path_buf(),
        children: collect_child_folders(root, 0, exclusions, include_hidden),
    })
}

fn collect_child_folders(
    dir: &Path,
    depth: usize,
    exclusions: &[String],
    include_hidden: bool,
) -> Vec<FolderNode> {
    const MAX_DEPTH: usize = 32;
    if depth >= MAX_DEPTH {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children: Vec<FolderNode> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() {
                return None;
            }
            let name = entry.file_name();
            let name_str = name.to_str()?;
            if (name_str.starts_with('.') && !include_hidden)
                || IGNORED_NAMES
                    .iter()
                    .any(|ignored| ignored.eq_ignore_ascii_case(name_str))
            {
                return None;
            }
            let path = entry.path();
            if exclusions.iter().any(|pattern| {
                let target = if pattern.contains('/') {
                    path.to_string_lossy().into_owned()
                } else {
                    name_str.to_string()
                };
                glob_match(pattern.trim(), &target)
            }) {
                return None;
            }
            Some(FolderNode {
                name: name_str.to_string(),
                path: path.clone(),
                children: collect_child_folders(&path, depth + 1, exclusions, include_hidden),
            })
        })
        .collect();
    children.sort_by(|a, b| natural_cmp(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)));
    children
}

/// Compara nombres tratando los tramos de dígitos como números:
/// `01 < 02 < 04 < 010 < 011`. Sin distinguir mayúsculas.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (start_i, start_j) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let number_a: u128 = a[start_i..i]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            let number_b: u128 = b[start_j..j]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            if number_a != number_b {
                return number_a.cmp(&number_b);
            }
            if i - start_i != j - start_j {
                return (i - start_i).cmp(&(j - start_j));
            }
        } else {
            if a[i] != b[j] {
                return a[i].cmp(&b[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn sort_photos(photos: &mut [Photo]) {
    photos.sort_by(|a, b| {
        b.taken_at
            .cmp(&a.taken_at)
            .then_with(|| a.filename.to_lowercase().cmp(&b.filename.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn best_root_for(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
}

fn inspect_photo(path: &Path, root: &Path, metadata: &Metadata) -> Photo {
    let is_video = is_supported_video(path);
    let exif = if is_video {
        ExifInfo {
            taken_at: None,
            orientation: 1,
        }
    } else {
        read_exif_info(path)
    };

    let mut video_codec = None;
    let mut audio_codec = None;
    let (dimensions, duration_ms) = if is_video {
        match media::probe_video(path) {
            Some(meta) => {
                video_codec = meta.video_codec;
                audio_codec = meta.audio_codec;
                if meta.width > 0 && meta.height > 0 {
                    ((meta.width, meta.height), meta.duration_ms)
                } else {
                    ((0, 0), meta.duration_ms)
                }
            }
            None => ((0, 0), None),
        }
    } else {
        let mut dimensions = read_dimensions(path).unwrap_or((0, 0));
        if matches!(exif.orientation, 5..=8) {
            dimensions = (dimensions.1, dimensions.0);
        }
        (dimensions, None)
    };
    let (width, height) = dimensions;
    let aspect_ratio = if width > 0 && height > 0 {
        f64::from(width) / f64::from(height)
    } else if is_video {
        16.0 / 9.0
    } else {
        1.0
    };

    let modified_ms = metadata
        .modified()
        .map(system_time_to_millis)
        .unwrap_or_default();
    let fallback_taken_at = modified_ms.div_euclid(1000);
    let (taken_at, has_exif_date) = match exif.taken_at {
        Some(timestamp) => (timestamp, true),
        None => (fallback_taken_at, false),
    };

    let path_bytes = path.as_os_str().as_encoded_bytes();
    let hash = blake3::hash(path_bytes).to_hex().to_string();

    Photo {
        id: hash[..24].to_string(),
        path: path.to_path_buf(),
        folder: path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf(),
        root: root.to_path_buf(),
        filename: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("foto")
            .to_string(),
        width,
        height,
        aspect_ratio,
        taken_at,
        date: local_date_for_timestamp(taken_at),
        modified_ms,
        size_bytes: metadata.len(),
        format: photo_format(path),
        has_exif_date,
        kind: if is_video {
            MediaKind::Video
        } else {
            MediaKind::Image
        },
        duration_ms,
        orientation: if is_video {
            1
        } else {
            exif.orientation.clamp(1, 8)
        },
        video_codec,
        audio_codec,
    }
}

fn system_time_to_millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
        Err(error) => -i64::try_from(error.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

fn local_date_for_timestamp(timestamp: i64) -> String {
    match Local.timestamp_opt(timestamp, 0).single() {
        Some(datetime) => datetime.format("%Y-%m-%d").to_string(),
        None => Utc
            .timestamp_opt(timestamp, 0)
            .single()
            .map(|datetime| datetime.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
    }
}

fn read_dimensions(path: &Path) -> Option<(u32, u32)> {
    ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

#[derive(Default)]
struct ExifInfo {
    taken_at: Option<i64>,
    orientation: u16,
}

/// Fecha de captura EXIF en segundos Unix (None si no tiene).
pub fn photo_taken_at(path: &Path) -> Option<i64> {
    read_exif_info(path).taken_at
}

/// Orientación EXIF del archivo (1 si no tiene o no se pudo leer).
pub fn photo_orientation(path: &Path) -> u16 {
    let value = read_exif_info(path).orientation;
    if (1..=8).contains(&value) {
        value
    } else {
        1
    }
}

fn read_exif_info(path: &Path) -> ExifInfo {
    let mut info = ExifInfo {
        taken_at: None,
        orientation: 1,
    };

    // Se extrae solo el bloque EXIF sin recorrer los datos comprimidos de la
    // imagen: en carpetas grandes esto evita leer entera cada foto al escanear.
    let raw_exif = match photo_format(path).as_str() {
        "jpg" | "jpeg" | "jfif" => read_jpeg_exif(path),
        "png" => read_png_exif(path),
        "webp" => read_webp_exif(path),
        "tif" | "tiff" => fs::read(path).ok(),
        _ => None,
    };
    let Some(raw_exif) = raw_exif else {
        return info;
    };
    let Ok(exif) = exif::Reader::new().read_raw(raw_exif) else {
        return info;
    };

    info.taken_at = exif_datetime(&exif, Tag::DateTimeOriginal)
        .or_else(|| exif_datetime(&exif, Tag::DateTimeDigitized))
        .or_else(|| exif_datetime(&exif, Tag::DateTime))
        .and_then(exif_naive_to_timestamp);

    if let Some(field) = exif.get_field(Tag::Orientation, In::PRIMARY) {
        if let Value::Short(values) = &field.value {
            if let Some(value) = values.first() {
                info.orientation = *value;
            }
        }
    }
    info
}

/// Lee el segmento APP1 EXIF de un JPEG deteniéndose al llegar al inicio de
/// los datos de imagen (SOS) si no aparece antes.
fn read_jpeg_exif(path: &Path) -> Option<Vec<u8>> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }
    let mut byte = [0u8; 1];
    loop {
        // Buscar el prefijo 0xFF de un marcador.
        loop {
            reader.read_exact(&mut byte).ok()?;
            if byte[0] == 0xFF {
                break;
            }
        }
        let code;
        loop {
            reader.read_exact(&mut byte).ok()?;
            if byte[0] != 0xFF {
                code = byte[0];
                break;
            }
        }
        match code {
            0x00 | 0x01 | 0xD0..=0xD7 => continue,
            // EOI o inicio del flujo comprimido: ya no hay EXIF por leer.
            0xDA | 0xD9 => return None,
            _ => {}
        }
        let mut len_bytes = [0u8; 2];
        reader.read_exact(&mut len_bytes).ok()?;
        let len = usize::from(u16::from_be_bytes(len_bytes));
        if len < 2 {
            return None;
        }
        let payload_len = len - 2;
        if code == 0xE1 && payload_len >= b"Exif\0\0".len() {
            let mut segment = vec![0u8; payload_len];
            reader.read_exact(&mut segment).ok()?;
            if segment.starts_with(b"Exif\0\0") {
                return Some(segment[6..].to_vec());
            }
        } else {
            reader.seek_relative(payload_len as i64).ok()?;
        }
    }
}

/// Lee un chunk `eXIf` de un PNG saltando el resto de chunks sin leerlos.
fn read_png_exif(path: &Path) -> Option<Vec<u8>> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut signature = [0u8; 8];
    reader.read_exact(&mut signature).ok()?;
    if signature != *b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    loop {
        let mut header = [0u8; 8];
        reader.read_exact(&mut header).ok()?;
        let len = u64::from(u32::from_be_bytes(header[0..4].try_into().ok()?));
        let chunk_type = &header[4..8];
        if chunk_type == b"eXIf" {
            if len > 32 * 1024 * 1024 {
                return None;
            }
            let mut data = vec![0u8; usize::try_from(len).ok()?];
            reader.read_exact(&mut data).ok()?;
            return Some(data);
        }
        if chunk_type == b"IEND" {
            return None;
        }
        reader
            .seek_relative(i64::try_from(len.checked_add(4)?).ok()?)
            .ok()?;
    }
}

/// Lee un chunk `EXIF` de un WebP saltando el resto de chunks.
fn read_webp_exif(path: &Path) -> Option<Vec<u8>> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut header = [0u8; 12];
    reader.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return None;
    }
    let mut remaining = i64::from(u32::from_le_bytes(header[4..8].try_into().ok()?)) - 4;
    while remaining >= 8 {
        let mut chunk = [0u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        remaining -= 8;
        let size = u64::from(u32::from_le_bytes(chunk[4..8].try_into().ok()?));
        let padded = size.checked_add(size & 1)?;
        if i64::try_from(padded).ok()? > remaining {
            return None;
        }
        if &chunk[0..4] == b"EXIF" {
            if size > 32 * 1024 * 1024 {
                return None;
            }
            let mut data = vec![0u8; usize::try_from(size).ok()?];
            reader.read_exact(&mut data).ok()?;
            return Some(data);
        }
        reader.seek_relative(i64::try_from(padded).ok()?).ok()?;
        remaining -= i64::try_from(padded).ok()?;
    }
    None
}

fn exif_datetime(exif: &Exif, tag: Tag) -> Option<NaiveDateTime> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let Value::Ascii(values) = &field.value else {
        return None;
    };
    let raw = values.first()?;
    let text = std::str::from_utf8(raw).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if text.len() < 19 {
        return None;
    }
    NaiveDateTime::parse_from_str(&text[..19], "%Y:%m:%d %H:%M:%S").ok()
}

fn exif_naive_to_timestamp(naive: NaiveDateTime) -> Option<i64> {
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(datetime) => Some(datetime.timestamp()),
        LocalResult::Ambiguous(first, _) => Some(first.timestamp()),
        // Hora local inexistente (cambio de horario): se interpreta como UTC.
        LocalResult::None => Some(Utc.from_utc_datetime(&naive).timestamp()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn save_image(path: &Path, width: u32, height: u32, color: [u8; 3]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let image = RgbImage::from_fn(width, height, |_, _| Rgb(color));
        image.save(path).unwrap();
    }

    #[test]
    fn supported_extensions_are_case_insensitive() {
        for name in ["a.jpg", "b.JPEG", "c.Png", "d.webp", "e.tiff", "f.jfif"] {
            assert!(is_supported_image(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "b.svg", "c.heic", "sin_extension"] {
            assert!(!is_supported_image(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn recognizes_video_extensions_without_confusing_images() {
        for name in ["a.mp4", "b.M4V", "c.webm", "d.MOV", "e.mkv", "f.avi"] {
            assert!(is_supported_video(Path::new(name)), "{name}");
            assert!(is_supported_media(Path::new(name)), "{name}");
            assert!(!is_supported_image(Path::new(name)), "{name}");
        }
        for name in ["a.jpg", "b.txt", "c.heic"] {
            assert!(!is_supported_video(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn folder_tree_nests_visible_subfolders_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        fs::create_dir_all(root.join("viaje/2025")).unwrap();
        fs::create_dir_all(root.join("familia")).unwrap();
        fs::create_dir_all(root.join(".oculta")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();

        let tree = folder_tree(&root, &[], false).unwrap();
        assert_eq!(tree.name, "fotos");
        assert_eq!(tree.path, root);
        assert_eq!(tree.children.len(), 2);
        assert_eq!(tree.children[0].name, "familia");
        assert_eq!(tree.children[1].name, "viaje");
        assert_eq!(tree.children[1].children[0].name, "2025");
        assert!(tree.children[1].children[0].children.is_empty());

        assert!(folder_tree(&root.join("no-existe"), &[], false).is_none());
    }

    #[test]
    fn scans_recursively_skips_hidden_and_ignored_and_reads_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        save_image(&root.join("horizontal.png"), 80, 40, [200, 10, 10]);
        save_image(
            &root.join("sub").join("vertical.jpg"),
            30,
            60,
            [10, 200, 10],
        );
        save_image(&root.join(".oculta").join("no.png"), 20, 20, [0, 0, 0]);
        save_image(&root.join("node_modules").join("no.png"), 20, 20, [0, 0, 0]);
        save_image(&root.join(".punto.png"), 20, 20, [0, 0, 0]);
        fs::write(root.join("notas.txt"), b"no es una foto").unwrap();

        let scanner = Scanner::new();
        let outcome = scanner.scan_folder_blocking(&root);
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert_eq!(outcome.photos.len(), 2);

        let horizontal = outcome
            .photos
            .iter()
            .find(|p| p.filename == "horizontal.png")
            .unwrap();
        assert_eq!((horizontal.width, horizontal.height), (80, 40));
        assert!((horizontal.aspect_ratio - 2.0).abs() < f64::EPSILON);
        assert_eq!(horizontal.folder, root);
        assert_eq!(horizontal.root, root);
        assert_eq!(horizontal.format, "png");
        assert_eq!(horizontal.date.len(), 10);
        assert!(!horizontal.has_exif_date);
        assert_eq!(horizontal.id.len(), 24);

        let vertical = outcome
            .photos
            .iter()
            .find(|p| p.filename == "vertical.jpg")
            .unwrap();
        assert_eq!((vertical.width, vertical.height), (30, 60));
        assert!((vertical.aspect_ratio - 0.5).abs() < f64::EPSILON);
        assert_eq!(vertical.folder, root.join("sub"));
    }

    #[test]
    fn exclusions_filter_files_folders_and_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        save_image(&root.join("visible.png"), 20, 20, [1, 1, 1]);
        save_image(&root.join("ignorar-1.png"), 20, 20, [2, 2, 2]);
        save_image(&root.join("privada").join("secreta.png"), 20, 20, [3, 3, 3]);
        fs::create_dir_all(root.join("normal")).unwrap();

        let scanner = Scanner::new();
        scanner.set_exclusions(vec!["ignorar-*".to_string(), "privada".to_string()]);
        let outcome = scanner.scan_folder_blocking(&root);
        let names: Vec<&str> = outcome
            .photos
            .iter()
            .map(|photo| photo.filename.as_str())
            .collect();
        assert_eq!(names, vec!["visible.png"]);

        let tree = folder_tree(&root, &scanner.exclusions(), false).unwrap();
        assert_eq!(
            tree.children
                .iter()
                .map(|child| child.name.as_str())
                .collect::<Vec<_>>(),
            vec!["normal"]
        );

        assert!(glob_match("*.TMP", "basura.tmp"));
        assert!(glob_match("foto-?", "foto-3"));
        assert!(!glob_match("foto-?", "foto-33"));
        assert!(glob_match("*/cache/*", "/datos/cache/thumbs"));
    }

    #[test]
    fn folder_names_sort_naturally() {
        let mut names = vec!["010", "04", "01", "012", "02", "011", "03"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["01", "02", "03", "04", "010", "011", "012"]);

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        for name in ["010", "04", "01", "012", "02", "011", "03"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let tree = folder_tree(&root, &[], false).unwrap();
        let children: Vec<&str> = tree
            .children
            .iter()
            .map(|child| child.name.as_str())
            .collect();
        assert_eq!(children, vec!["01", "02", "03", "04", "010", "011", "012"]);
    }

    #[test]
    fn missing_folder_returns_warning_and_no_photos() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = Scanner::new().scan_folder_blocking(&dir.path().join("no-existe"));
        assert!(outcome.photos.is_empty());
        assert_eq!(outcome.warnings.len(), 1);
    }

    #[test]
    fn overlapping_roots_do_not_duplicate_photos() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        let nested = root.join("viaje");
        save_image(&root.join("a.jpg"), 40, 20, [1, 2, 3]);
        save_image(&nested.join("b.jpg"), 20, 40, [4, 5, 6]);

        let outcome = Scanner::new().scan_roots_blocking(&[root.clone(), nested.clone()]);
        assert_eq!(outcome.photos.len(), 2);
    }

    #[test]
    fn cache_is_reused_and_invalidated_when_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        let path = root.join("foto.png");
        save_image(&path, 40, 20, [255, 0, 0]);

        let scanner = Scanner::new();
        let first = scanner.scan_folder_blocking(&root);
        assert_eq!(first.photos[0].width, 40);
        let cached = scanner.scan_folder_blocking(&root);
        assert_eq!(first.photos[0], cached.photos[0]);

        // Cambia el contenido y las dimensiones; el fingerprint debe detectarlo.
        save_image(&path, 15, 45, [0, 0, 255]);
        let updated = scanner.scan_folder_blocking(&root);
        assert_eq!(
            (updated.photos[0].width, updated.photos[0].height),
            (15, 45)
        );

        scanner.invalidate(&[path]);
        assert!(scanner.cache.read().unwrap().is_empty());
    }

    #[test]
    fn stream_starts_with_cached_list_and_emits_only_differences() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        save_image(&root.join("a.png"), 40, 20, [1, 2, 3]);
        save_image(&root.join("b.png"), 20, 40, [4, 5, 6]);
        let index = dir.path().join("cache/index.json");

        let collect = |scanner: &Scanner| {
            let mut events = Vec::new();
            scanner.stream_scan_blocking(std::slice::from_ref(&root), 60, |event| {
                events.push(event);
                true
            });
            events
        };

        // Primera pasada: el índice está vacío, todo llega como novedad.
        let first = collect(&Scanner::with_index(index.clone()));
        assert!(first
            .iter()
            .all(|event| matches!(event, ScanEvent::Updated(_))));
        let total: usize = first
            .iter()
            .map(|event| match event {
                ScanEvent::Updated(photos) => photos.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(total, 2);

        // Segunda pasada con otra instancia: lista cacheada y ninguna diferencia.
        let scanner = Scanner::with_index(index);
        let second = collect(&scanner);
        assert!(matches!(&second[0], ScanEvent::Cached(photos) if photos.len() == 2));
        assert!(!second
            .iter()
            .any(|event| matches!(event, ScanEvent::Updated(_) | ScanEvent::Removed(_))));

        // Cambia un archivo y desaparece otro: solo se envía eso.
        std::thread::sleep(std::time::Duration::from_millis(20));
        save_image(&root.join("a.png"), 50, 50, [9, 9, 9]);
        fs::remove_file(root.join("b.png")).unwrap();
        let third = collect(&scanner);
        assert!(matches!(&third[0], ScanEvent::Cached(photos) if photos.len() == 2));
        let updated: Vec<&Photo> = third
            .iter()
            .flat_map(|event| match event {
                ScanEvent::Updated(photos) => photos.iter().collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].filename, "a.png");
        assert_eq!((updated[0].width, updated[0].height), (50, 50));
        let removed: Vec<&PathBuf> = third
            .iter()
            .flat_map(|event| match event {
                ScanEvent::Removed(paths) => paths.iter().collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(removed, vec![&root.join("b.png")]);

        // Una raíz no disponible no vacía la lista ni elimina entradas.
        let mut events = Vec::new();
        scanner.stream_scan_blocking(&[dir.path().join("no-existe")], 60, |event| {
            events.push(event);
            true
        });
        assert!(events.is_empty());
    }

    #[test]
    fn folder_cover_prefers_the_scanned_index_and_falls_back_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        save_image(&root.join("a.png"), 20, 20, [1, 1, 1]);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        save_image(&root.join("b.png"), 20, 20, [2, 2, 2]);
        save_image(&root.join("sub").join("c.png"), 20, 20, [3, 3, 3]);

        // Sin índice se usa el primer archivo directo (orden por nombre).
        let scanner = Scanner::new();
        let cover = scanner.cover_for_folder(&root).unwrap();
        assert_eq!(cover.path, root.join("a.png"));

        // Con índice se elige la foto más reciente, incluidas subcarpetas.
        scanner.scan_folder_blocking(&root);
        let cover = scanner.cover_for_folder(&root).unwrap();
        assert!(cover.path.starts_with(&root));
        assert!(cover.path.ends_with("b.png") || cover.path.ends_with("c.png"));
        assert!(scanner
            .cover_for_folder(&dir.path().join("no-existe"))
            .is_none());
    }

    #[test]
    fn persistent_index_reuses_metadata_across_instances() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        let path = root.join("foto.png");
        save_image(&path, 40, 20, [1, 2, 3]);
        let index = dir.path().join("cache/metadata-index.json");

        let first = Scanner::with_index(index.clone()).scan_folder_blocking(&root);
        assert!(index.is_file());

        let scanner = Scanner::with_index(index);
        assert!(scanner.cache.read().unwrap().contains_key(path.as_path()));
        let second = scanner.scan_folder_blocking(&root);
        assert_eq!(first.photos, second.photos);
    }

    #[test]
    fn corrupt_or_old_index_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.json");
        fs::write(&index, b"{ esto no es json").unwrap();
        assert!(Scanner::with_index(index).cache.read().unwrap().is_empty());

        let index = dir.path().join("viejo.json");
        let old = PersistedIndex {
            version: INDEX_VERSION,
            entries: HashMap::from([(
                PathBuf::from("/ruta/antigua.jpg"),
                CachedEntry {
                    fingerprint: Fingerprint {
                        size: 1,
                        modified: None,
                    },
                    photo: Photo {
                        id: "x".into(),
                        path: PathBuf::from("/ruta/antigua.jpg"),
                        folder: PathBuf::from("/ruta"),
                        root: PathBuf::from("/ruta"),
                        filename: "antigua.jpg".into(),
                        width: 1,
                        height: 1,
                        aspect_ratio: 1.0,
                        taken_at: 0,
                        date: "2020-01-01".into(),
                        modified_ms: 0,
                        size_bytes: 1,
                        format: "jpg".into(),
                        has_exif_date: false,
                        kind: MediaKind::Image,
                        duration_ms: None,
                        orientation: 1,
                        video_codec: None,
                        audio_codec: None,
                    },
                    last_seen: 0,
                },
            )]),
        };
        storage::atomic_write_json(&index, &old).unwrap();
        assert!(Scanner::with_index(index).cache.read().unwrap().is_empty());
    }

    #[test]
    fn photos_for_refs_uses_best_registered_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fotos");
        let nested = root.join("viaje");
        let path = nested.join("a.jpg");
        save_image(&path, 30, 20, [9, 9, 9]);

        let reference = PhotoRef {
            path: path.clone(),
            folder: nested.clone(),
        };
        let scanner = Scanner::new();
        let photos =
            scanner.photos_for_refs_blocking(&[reference], &[root.clone(), nested.clone()]);
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].root, nested);
        assert_eq!(photos[0].path, path);
    }
}
