//! Carpetas protegidas con contraseña (`locks.json`).
//!
//! Solo se guarda un hash Argon2id con su sal: nunca la contraseña. El candado
//! protege el acceso dentro de la aplicación (las carpetas bloqueadas no se
//! escanean ni se sirven), pero no cifra los archivos: otro proceso con acceso
//! al disco podría leerlos igualmente.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};

use crate::config::is_clean_absolute;
use crate::paths::AppPaths;
use crate::storage;

pub const LOCKS_VERSION: u32 = 1;
pub const MAX_PASSWORD_CHARS: usize = 200;
pub const MIN_PASSWORD_CHARS: usize = 4;

fn default_version() -> u32 {
    LOCKS_VERSION
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockEntry {
    pub salt: String,
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub folders: BTreeMap<PathBuf, LockEntry>,
}

impl Default for LockStore {
    fn default() -> Self {
        Self {
            version: LOCKS_VERSION,
            folders: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    UnsupportedVersion(u32),
    InvalidPath(PathBuf),
    Invalid(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de candados no soportada: {version}")
            }
            Self::InvalidPath(path) => write!(f, "ruta de candado no válida: {}", path.display()),
            Self::Invalid(reason) => write!(f, "candado inválido: {reason}"),
        }
    }
}

impl std::error::Error for LockError {}

impl LockStore {
    pub fn validate(&self) -> Result<(), LockError> {
        if self.version != LOCKS_VERSION {
            return Err(LockError::UnsupportedVersion(self.version));
        }
        for (path, entry) in &self.folders {
            if !is_clean_absolute(path) {
                return Err(LockError::InvalidPath(path.clone()));
            }
            if entry.salt.is_empty() || entry.hash.is_empty() {
                return Err(LockError::Invalid(format!(
                    "el candado de {} no tiene sal o hash",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    pub fn is_protected(&self, path: &Path) -> bool {
        self.folders.contains_key(path)
    }

    /// `true` si `path` está dentro de una carpeta protegida (ella incluida).
    pub fn protects(&self, path: &Path) -> bool {
        self.folders
            .keys()
            .any(|folder| path == folder || path.starts_with(folder))
    }

    pub fn protected_folders(&self) -> Vec<PathBuf> {
        self.folders.keys().cloned().collect()
    }

    /// Asigna (o cambia) la contraseña de una carpeta.
    pub fn set_password(&mut self, path: PathBuf, password: &str) -> Result<(), LockError> {
        if !is_clean_absolute(&path) {
            return Err(LockError::InvalidPath(path));
        }
        validate_password(password)?;
        let salt = SaltString::encode_b64(uuid::Uuid::new_v4().as_bytes())
            .map_err(|error| LockError::Invalid(error.to_string()))?;
        let hash = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|error| LockError::Invalid(error.to_string()))?
            .to_string();
        self.folders.insert(
            path,
            LockEntry {
                salt: salt.to_string(),
                hash,
            },
        );
        Ok(())
    }

    /// Comprueba la contraseña de una carpeta protegida.
    pub fn verify(&self, path: &Path, password: &str) -> Result<bool, LockError> {
        let Some(entry) = self.folders.get(path) else {
            return Err(LockError::Invalid(format!(
                "la carpeta no está protegida: {}",
                path.display()
            )));
        };
        let parsed = PasswordHash::new(&entry.hash)
            .map_err(|error| LockError::Invalid(error.to_string()))?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        self.folders.remove(path).is_some()
    }
}

fn validate_password(password: &str) -> Result<(), LockError> {
    let length = password.chars().count();
    if length < MIN_PASSWORD_CHARS {
        return Err(LockError::Invalid(format!(
            "la contraseña debe tener al menos {MIN_PASSWORD_CHARS} caracteres"
        )));
    }
    if length > MAX_PASSWORD_CHARS {
        return Err(LockError::Invalid(format!(
            "la contraseña puede tener como máximo {MAX_PASSWORD_CHARS} caracteres"
        )));
    }
    Ok(())
}

/// Estado de desbloqueo de esta sesión de la aplicación (en memoria).
///
/// Las carpetas desbloqueadas se vuelven a bloquear tras `timeout` sin
/// actividad o al cerrar la aplicación.
#[derive(Debug)]
pub struct LockRuntime {
    unlocked: HashSet<PathBuf>,
    last_activity: Instant,
}

impl LockRuntime {
    pub fn new() -> Self {
        Self {
            unlocked: HashSet::new(),
            last_activity: Instant::now(),
        }
    }

    pub fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    /// Bloquea lo desbloqueado si se superó el tiempo de inactividad.
    /// Devuelve `true` si algo se bloqueó.
    pub fn expire(&mut self, timeout: Duration) -> bool {
        if !self.unlocked.is_empty() && self.last_activity.elapsed() >= timeout {
            self.unlocked.clear();
            return true;
        }
        false
    }

    pub fn unlock(&mut self, path: PathBuf) {
        self.unlocked.insert(path);
        self.touch();
    }

    /// Bloquea una carpeta o todas (`None`). Devuelve cuántas se bloquearon.
    pub fn lock(&mut self, path: Option<&Path>) -> usize {
        match path {
            Some(path) => usize::from(self.unlocked.remove(path)),
            None => {
                let count = self.unlocked.len();
                self.unlocked.clear();
                count
            }
        }
    }

    /// `true` si la ruta está cubierta por alguna carpeta desbloqueada.
    pub fn is_unlocked(&self, path: &Path) -> bool {
        self.unlocked
            .iter()
            .any(|folder| path == folder || path.starts_with(folder))
    }

    #[cfg(test)]
    pub fn unlocked_folders(&self) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = self.unlocked.iter().cloned().collect();
        folders.sort();
        folders
    }

    pub fn is_empty(&self) -> bool {
        self.unlocked.is_empty()
    }
}

pub struct LoadedLocks {
    pub store: LockStore,
    pub warning: Option<String>,
}

pub fn load_or_init(paths: &AppPaths) -> io::Result<LoadedLocks> {
    let file = paths.locks_file();
    match storage::read_json::<LockStore>(&file) {
        Ok(Some(store)) => match store.validate() {
            Ok(()) => Ok(LoadedLocks {
                store,
                warning: None,
            }),
            Err(error) => recover_invalid(paths, error.to_string()),
        },
        Ok(None) => {
            let store = LockStore::default();
            save(paths, &store)?;
            Ok(LoadedLocks {
                store,
                warning: None,
            })
        }
        Err(error) => recover_invalid(paths, error.to_string()),
    }
}

fn recover_invalid(paths: &AppPaths, reason: String) -> io::Result<LoadedLocks> {
    let moved = storage::preserve_invalid_file(&paths.locks_file())?;
    let store = LockStore::default();
    save(paths, &store)?;
    let warning = match moved {
        Some(backup) => format!(
            "locks.json no era válido ({reason}); se conservó como {} y se creó un almacén vacío",
            backup.display()
        ),
        None => format!("locks.json no era válido ({reason}); se creó un almacén vacío"),
    };
    Ok(LoadedLocks {
        store,
        warning: Some(warning),
    })
}

pub fn save(paths: &AppPaths, store: &LockStore) -> io::Result<()> {
    store
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    storage::atomic_write_json(&paths.locks_file(), store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip_and_removal() {
        let mut store = LockStore::default();
        let folder = PathBuf::from("/fotos/privado");
        store.set_password(folder.clone(), "clave-segura").unwrap();
        assert!(store.is_protected(&folder));
        assert!(store.verify(&folder, "clave-segura").unwrap());
        assert!(!store.verify(&folder, "otra-clave").unwrap());
        assert!(store.protects(&folder.join("sub")));
        assert!(!store.protects(Path::new("/fotos/otra")));
        assert!(store.validate().is_ok());

        assert!(store.set_password(PathBuf::from("relativa"), "clave").is_err());
        assert!(store.set_password(PathBuf::from("/x"), "ab").is_err());
        assert!(!store.folders.get(&folder).unwrap().hash.contains("clave"));

        assert!(store.remove(&folder));
        assert!(!store.is_protected(&folder));
    }

    #[test]
    fn validates_relative_paths_and_versions() {
        let mut store = LockStore::default();
        store.folders.insert(
            PathBuf::from("relativa"),
            LockEntry {
                salt: "s".to_string(),
                hash: "h".to_string(),
            },
        );
        assert!(matches!(
            store.validate(),
            Err(LockError::InvalidPath(_))
        ));
        let store = LockStore {
            version: 9,
            ..Default::default()
        };
        assert!(matches!(
            store.validate(),
            Err(LockError::UnsupportedVersion(9))
        ));
    }

    #[test]
    fn runtime_unlocks_expires_and_locks() {
        let mut runtime = LockRuntime::new();
        runtime.unlock(PathBuf::from("/a"));
        assert!(runtime.is_unlocked(Path::new("/a/b/c.jpg")));
        assert!(!runtime.is_unlocked(Path::new("/b/c.jpg")));

        assert!(!runtime.expire(Duration::from_secs(3600)));
        assert!(runtime.expire(Duration::from_secs(0)));
        assert!(runtime.is_empty());

        runtime.unlock(PathBuf::from("/a"));
        runtime.unlock(PathBuf::from("/b"));
        assert_eq!(runtime.lock(Some(Path::new("/a"))), 1);
        assert_eq!(runtime.unlocked_folders(), vec![PathBuf::from("/b")]);
        assert_eq!(runtime.lock(None), 1);
    }

    #[test]
    fn store_roundtrips_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        paths.ensure().unwrap();
        let mut store = LockStore::default();
        let folder = PathBuf::from("/fotos/privado");
        store.set_password(folder.clone(), "clave-segura").unwrap();
        save(&paths, &store).unwrap();
        let loaded = load_or_init(&paths).unwrap();
        assert_eq!(loaded.store, store);
        assert!(loaded.store.verify(&folder, "clave-segura").unwrap());
    }
}
