//! Utilidades comunes de persistencia.
//!
//! Todo el estado se escribe de forma atómica: primero en un archivo temporal
//! dentro del mismo directorio y después con un `rename`, para evitar dejar
//! archivos JSON a medio escribir si la aplicación se cierra inesperadamente.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Local;
use serde::de::DeserializeOwned;
use serde::Serialize;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Escribe `contents` en `path` de manera atómica.
pub fn atomic_write_bytes(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "la ruta no tiene directorio padre",
        )
    })?;
    fs::create_dir_all(parent)?;

    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "la ruta no tiene nombre de archivo",
        )
    })?;
    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let temp_path = parent.join(temp_name);

    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    Ok(())
}

/// Serializa como JSON legible y lo guarda de forma atómica.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    json.push(b'\n');
    atomic_write_bytes(path, &json)
}

/// Lee y deserializa un JSON. Devuelve `Ok(None)` si el archivo no existe.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => {
            let value = serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            Ok(Some(value))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Ruta del respaldo que se conserva junto a un archivo editado.
pub fn backup_path_for(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "la ruta no tiene nombre de archivo",
        )
    })?;
    Ok(path.with_file_name(format!(".{}.visor-bak", name.to_string_lossy())))
}

/// Guarda el contenido actual de `path` antes de reemplazarlo.
///
/// Se intenta primero un enlace duro (no ocupa espacio y conserva el inode
/// original); si el sistema de archivos no lo permite se copia. Solo se
/// mantiene la última copia de seguridad.
pub fn backup_sibling(path: &Path) -> io::Result<Option<PathBuf>> {
    let backup = backup_path_for(path)?;
    if backup.exists() {
        fs::remove_file(&backup)?;
    }
    match fs::hard_link(path, &backup) {
        Ok(()) => Ok(Some(backup)),
        Err(_) => {
            fs::copy(path, &backup)?;
            Ok(Some(backup))
        }
    }
}

/// Mueve un archivo inválido a un nombre fechado para no perder su contenido.
pub fn preserve_invalid_file(path: &Path) -> io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("estado.json");
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let mut candidate = parent.join(format!("{file_name}.invalido-{stamp}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = parent.join(format!("{file_name}.invalido-{stamp}-{suffix}"));
        suffix += 1;
    }
    fs::rename(path, &candidate)?;
    Ok(Some(candidate))
}

/// Copia un archivo de estado antes de restaurar un respaldo.
pub fn preserve_before_restore(path: &Path) -> io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("estado.json");
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let mut candidate = parent.join(format!("{file_name}.pre-restore-{stamp}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = parent.join(format!("{file_name}.pre-restore-{stamp}-{suffix}"));
        suffix += 1;
    }
    fs::copy(path, &candidate)?;
    Ok(Some(candidate))
}

/// Marca de tiempo UTC en RFC 3339, con segundos, para metadatos JSON.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct Sample {
        value: u32,
    }

    #[test]
    fn atomic_json_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("sample.json");
        atomic_write_json(&path, &Sample { value: 7 }).unwrap();
        let loaded: Sample = read_json(&path).unwrap().unwrap();
        assert_eq!(loaded, Sample { value: 7 });

        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn missing_json_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let loaded: Option<Sample> = read_json(&dir.path().join("missing.json")).unwrap();
        assert!(loaded.is_none());
    }

    #[test]
    fn backup_sibling_keeps_the_previous_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.jpg");
        fs::write(&path, b"original").unwrap();

        let backup = backup_sibling(&path).unwrap().unwrap();
        assert_eq!(backup, dir.path().join(".foto.jpg.visor-bak"));

        // El flujo real reemplaza el original con un rename atómico; el
        // respaldo conserva entonces el inodo anterior.
        let edited = dir.path().join("editada.jpg");
        fs::write(&edited, b"editada").unwrap();
        fs::rename(&edited, &path).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"original");

        // Solo se conserva la última copia.
        let again = backup_sibling(&path).unwrap().unwrap();
        assert_eq!(again, backup);
        assert_eq!(fs::read(&again).unwrap(), b"editada");
        assert_eq!(fs::read(dir.path().join("foto.jpg")).unwrap(), b"editada");
    }

    #[test]
    fn invalid_file_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, b"{ roto").unwrap();
        let moved = preserve_invalid_file(&path).unwrap().unwrap();
        assert!(!path.exists());
        assert!(moved.exists());
        assert_eq!(fs::read(moved).unwrap(), b"{ roto");
    }
}
