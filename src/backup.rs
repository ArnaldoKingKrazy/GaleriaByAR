//! Respaldo y restauración de configuraciones y álbumes.
//!
//! El respaldo es un único JSON legible con configuración y álbumes. No
//! contiene fotos ni miniaturas: las referencias a archivos ausentes son
//! válidas y se conservan tal cual. La restauración valida toda la estructura
//! antes de escribir nada y guarda una copia del estado anterior.

use std::fmt;
use std::path::PathBuf;

use chrono::DateTime;
use serde::{Deserialize, Serialize};

use crate::albums::{self, AlbumStore};
use crate::config::{self, AppConfig, DefaultView};
use crate::faces::{self, FaceStore};
use crate::marks::{self, MarkStore};
use crate::paths::AppPaths;
use crate::storage;

pub const BACKUP_FORMAT: &str = "visor_fotos_backup";
pub const BACKUP_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    pub format: String,
    pub version: u32,
    pub exported_at: String,
    pub app_version: String,
    pub config: AppConfig,
    pub albums: AlbumStore,
    /// Favoritos, estrellas y etiquetas (opcional en respaldos antiguos).
    #[serde(default)]
    pub marks: MarkStore,
    /// Rostros detectados y personas asignadas (opcional en respaldos antiguos).
    #[serde(default)]
    pub faces: FaceStore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    InvalidJson(String),
    InvalidFormat(String),
    UnsupportedVersion(u32),
    InvalidTimestamp,
    InvalidAppVersion,
    InvalidConfig(String),
    InvalidAlbums(String),
    InvalidMarks(String),
    InvalidFaces(String),
    DefaultAlbumMissing(String),
    Serialize(String),
    Io(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(reason) => write!(f, "el respaldo no es un JSON válido: {reason}"),
            Self::InvalidFormat(format) => {
                write!(
                    f,
                    "el archivo no es un respaldo de Visor de Fotos (formato: {format:?})"
                )
            }
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de respaldo no soportada: {version}")
            }
            Self::InvalidTimestamp => write!(f, "la fecha de exportación no es RFC 3339 válida"),
            Self::InvalidAppVersion => write!(f, "la versión de la aplicación no es válida"),
            Self::InvalidConfig(reason) => {
                write!(f, "configuración inválida en el respaldo: {reason}")
            }
            Self::InvalidAlbums(reason) => write!(f, "álbumes inválidos en el respaldo: {reason}"),
            Self::InvalidMarks(reason) => {
                write!(f, "marcadores inválidos en el respaldo: {reason}")
            }
            Self::InvalidFaces(reason) => {
                write!(f, "rostros inválidos en el respaldo: {reason}")
            }
            Self::DefaultAlbumMissing(id) => {
                write!(
                    f,
                    "la vista predeterminada apunta al álbum inexistente {id}"
                )
            }
            Self::Serialize(reason) => write!(f, "no se pudo serializar el respaldo: {reason}"),
            Self::Io(reason) => write!(f, "error de disco al restaurar: {reason}"),
        }
    }
}

impl std::error::Error for BackupError {}

impl Backup {
    pub fn validate(&self) -> Result<(), BackupError> {
        if self.format != BACKUP_FORMAT {
            return Err(BackupError::InvalidFormat(self.format.clone()));
        }
        if self.version != BACKUP_VERSION {
            return Err(BackupError::UnsupportedVersion(self.version));
        }
        if DateTime::parse_from_rfc3339(&self.exported_at).is_err() {
            return Err(BackupError::InvalidTimestamp);
        }
        if self.app_version.trim().is_empty() || self.app_version.chars().any(char::is_control) {
            return Err(BackupError::InvalidAppVersion);
        }
        self.config
            .validate()
            .map_err(|error| BackupError::InvalidConfig(error.to_string()))?;
        self.albums
            .validate()
            .map_err(|error| BackupError::InvalidAlbums(error.to_string()))?;
        self.marks
            .validate()
            .map_err(|error| BackupError::InvalidMarks(error.to_string()))?;
        self.faces
            .validate()
            .map_err(|error| BackupError::InvalidFaces(error.to_string()))?;

        if let DefaultView::Album { album_id } = &self.config.default_view {
            if !self.albums.contains_album(album_id) {
                return Err(BackupError::DefaultAlbumMissing(album_id.clone()));
            }
        }
        Ok(())
    }
}

/// Construye un respaldo coherente del estado actual.
pub fn build_backup(
    config: &AppConfig,
    albums: &AlbumStore,
    marks: &MarkStore,
    faces: &FaceStore,
) -> Result<Backup, BackupError> {
    let backup = Backup {
        format: BACKUP_FORMAT.to_string(),
        version: BACKUP_VERSION,
        exported_at: storage::now_rfc3339(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        config: config.clone(),
        albums: albums.clone(),
        marks: marks.clone(),
        faces: faces.clone(),
    };
    backup.validate()?;
    Ok(backup)
}

/// Serializa un respaldo ya validado como JSON legible.
pub fn to_pretty_json(backup: &Backup) -> Result<String, BackupError> {
    backup.validate()?;
    let mut json = serde_json::to_string_pretty(backup)
        .map_err(|error| BackupError::Serialize(error.to_string()))?;
    json.push('\n');
    Ok(json)
}

/// Parsea y valida un respaldo recibido. No escribe nada en disco.
pub fn parse_backup(json: &str) -> Result<Backup, BackupError> {
    let backup: Backup =
        serde_json::from_str(json).map_err(|error| BackupError::InvalidJson(error.to_string()))?;
    backup.validate()?;
    Ok(backup)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Copias del estado anterior, si existían, para poder recuperarlo a mano.
    pub pre_restore_files: Vec<PathBuf>,
}

/// Valida y aplica un respaldo de forma atómica por archivo.
///
/// Antes de sobrescribir guarda copias `.pre-restore-*` de `config.json` y
/// `albums.json`. Si falla la escritura de los álbumes, intenta revertir la
/// configuración al valor en memoria. No toca ninguna foto.
pub fn restore_backup(
    paths: &AppPaths,
    current_config: &AppConfig,
    current_albums: &AlbumStore,
    current_marks: &MarkStore,
    current_faces: &FaceStore,
    backup: &Backup,
) -> Result<RestoreOutcome, BackupError> {
    backup.validate()?;
    paths
        .ensure()
        .map_err(|error| BackupError::Io(error.to_string()))?;

    let mut pre_restore_files = Vec::new();
    let config_file = paths.config_file();
    let albums_file = paths.albums_file();
    let marks_file = paths.marks_file();
    let faces_file = paths.faces_file();

    if let Some(copy) = storage::preserve_before_restore(&config_file)
        .map_err(|error| BackupError::Io(error.to_string()))?
    {
        pre_restore_files.push(copy);
    }
    if let Some(copy) = storage::preserve_before_restore(&albums_file)
        .map_err(|error| BackupError::Io(error.to_string()))?
    {
        pre_restore_files.push(copy);
    }
    if let Some(copy) = storage::preserve_before_restore(&marks_file)
        .map_err(|error| BackupError::Io(error.to_string()))?
    {
        pre_restore_files.push(copy);
    }
    if let Some(copy) = storage::preserve_before_restore(&faces_file)
        .map_err(|error| BackupError::Io(error.to_string()))?
    {
        pre_restore_files.push(copy);
    }

    config::save(paths, &backup.config).map_err(|error| BackupError::Io(error.to_string()))?;
    if let Err(error) = albums::save(paths, &backup.albums) {
        // La configuración ya se escribió: intentamos dejar el estado anterior.
        let rollback = config::save(paths, current_config);
        let _ = albums::save(paths, current_albums);
        return Err(BackupError::Io(match rollback {
            Ok(()) => error.to_string(),
            Err(rollback_error) => {
                format!("{error}; además falló la reversión de config.json: {rollback_error}")
            }
        }));
    }
    if let Err(error) = marks::save(paths, &backup.marks) {
        let rollback = config::save(paths, current_config);
        let _ = albums::save(paths, current_albums);
        let _ = marks::save(paths, current_marks);
        return Err(BackupError::Io(match rollback {
            Ok(()) => error.to_string(),
            Err(rollback_error) => {
                format!("{error}; además falló la reversión de config.json: {rollback_error}")
            }
        }));
    }
    if let Err(error) = faces::save(paths, &backup.faces) {
        let rollback = config::save(paths, current_config);
        let _ = albums::save(paths, current_albums);
        let _ = marks::save(paths, current_marks);
        let _ = faces::save(paths, current_faces);
        return Err(BackupError::Io(match rollback {
            Ok(()) => error.to_string(),
            Err(rollback_error) => {
                format!("{error}; además falló la reversión de config.json: {rollback_error}")
            }
        }));
    }

    Ok(RestoreOutcome { pre_restore_files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::albums::{Album, AlbumItem, PhotoRef};
    use std::fs;
    use std::path::Path;

    const NOW: &str = "2026-12-17T10:00:00Z";

    fn sample_state(dir: &Path) -> (AppConfig, AlbumStore, PathBuf) {
        let folder = dir.join("fotos");
        fs::create_dir_all(&folder).unwrap();
        let photo = folder.join("a.jpg");
        fs::write(&photo, b"contenido original").unwrap();

        let mut config = AppConfig::default();
        config.add_folder(folder.clone()).unwrap();

        let mut albums = AlbumStore::default();
        let id = albums.create("Vacaciones", NOW).unwrap().id.clone();
        albums
            .add_items(
                &id,
                &[PhotoRef {
                    path: photo.clone(),
                    folder: folder.clone(),
                }],
                NOW,
            )
            .unwrap();
        (config, albums, photo)
    }

    #[test]
    fn build_serialize_parse_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let (mut config, mut albums, _) = sample_state(dir.path());
        let album_id = albums.albums[0].id.clone();
        config
            .set_default_view(DefaultView::Album {
                album_id: album_id.clone(),
            })
            .unwrap();

        let backup = build_backup(&config, &albums, &MarkStore::default(), &FaceStore::default()).unwrap();
        let json = to_pretty_json(&backup).unwrap();
        let parsed = parse_backup(&json).unwrap();
        assert_eq!(parsed, backup);

        albums.delete(&album_id).unwrap();
        assert_ne!(parsed.albums, albums);
    }

    #[test]
    fn backup_with_missing_photo_files_is_structurally_valid() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _albums, photo) = sample_state(dir.path());
        fs::remove_file(&photo).unwrap();
        fs::remove_dir(photo.parent().unwrap()).unwrap();

        let albums = AlbumStore {
            version: 1,
            albums: vec![Album {
                id: "album-1".to_string(),
                name: "Álbum".to_string(),
                created_at: NOW.to_string(),
                updated_at: NOW.to_string(),
                items: vec![AlbumItem {
                    path: photo.clone(),
                    folder: photo.parent().unwrap().to_path_buf(),
                    added_at: NOW.to_string(),
                }],
                cover: None,
            }],
        };
        let backup = build_backup(&config, &albums, &MarkStore::default(), &FaceStore::default()).unwrap();
        assert!(parse_backup(&to_pretty_json(&backup).unwrap()).is_ok());
    }

    #[test]
    fn rejects_wrong_structure() {
        let dir = tempfile::tempdir().unwrap();
        let (config, albums, _) = sample_state(dir.path());
        let backup = build_backup(&config, &albums, &MarkStore::default(), &FaceStore::default()).unwrap();

        let mut wrong_format = backup.clone();
        wrong_format.format = "otra_cosa".to_string();
        assert!(matches!(
            wrong_format.validate(),
            Err(BackupError::InvalidFormat(_))
        ));

        let mut wrong_version = backup.clone();
        wrong_version.version = 99;
        assert!(matches!(
            wrong_version.validate(),
            Err(BackupError::UnsupportedVersion(99))
        ));

        let mut bad_time = backup.clone();
        bad_time.exported_at = "ayer".to_string();
        assert!(matches!(
            bad_time.validate(),
            Err(BackupError::InvalidTimestamp)
        ));

        let mut missing_album = backup.clone();
        missing_album.config.default_view = DefaultView::Album {
            album_id: "no-existe".to_string(),
        };
        assert!(matches!(
            missing_album.validate(),
            Err(BackupError::DefaultAlbumMissing(_))
        ));

        assert!(matches!(
            parse_backup(r#"{"format":"visor_fotos_backup"}"#),
            Err(BackupError::InvalidJson(_))
        ));

        let mut value = serde_json::to_value(&backup).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("extra".into(), true.into());
        assert!(matches!(
            parse_backup(&value.to_string()),
            Err(BackupError::InvalidJson(_))
        ));
    }

    #[test]
    fn restore_replaces_state_and_preserves_previous_copies() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        let (current_config, current_albums, _) = sample_state(&dir.path().join("actual"));

        config::save(&paths, &current_config).unwrap();
        albums::save(&paths, &current_albums).unwrap();
        let current_marks = MarkStore::default();
        marks::save(&paths, &current_marks).unwrap();
        let current_faces = FaceStore::default();
        faces::save(&paths, &current_faces).unwrap();

        let backup_state_dir = dir.path().join("respaldo");
        let (restored_config, restored_albums, photo) = sample_state(&backup_state_dir);
        let mut restored_marks = MarkStore::default();
        restored_marks.set(
            photo.clone(),
            marks::Mark {
                favorite: true,
                rating: 5,
                tags: vec!["recuerdo".to_string()],
            },
        );
        let restored_backup =
            build_backup(&restored_config, &restored_albums, &restored_marks, &FaceStore::default()).unwrap();
        let json = to_pretty_json(&restored_backup).unwrap();
        let parsed = parse_backup(&json).unwrap();

        let outcome = restore_backup(
            &paths,
            &current_config,
            &current_albums,
            &current_marks,
            &FaceStore::default(),
            &parsed,
        )
        .unwrap();
        assert_eq!(outcome.pre_restore_files.len(), 4);
        for copy in &outcome.pre_restore_files {
            assert!(copy.exists());
        }
        assert_eq!(
            config::load_or_init(&paths).unwrap().config,
            restored_config
        );
        assert_eq!(albums::load_or_init(&paths).unwrap().store, restored_albums);
        assert_eq!(marks::load_or_init(&paths).unwrap().store, restored_marks);
        assert_eq!(faces::load_or_init(&paths).unwrap().store, FaceStore::default());
        assert_eq!(fs::read(&photo).unwrap(), b"contenido original");
    }

    #[test]
    fn restore_does_not_write_anything_when_backup_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        let (current_config, current_albums, _) = sample_state(&dir.path().join("actual"));
        config::save(&paths, &current_config).unwrap();
        albums::save(&paths, &current_albums).unwrap();
        let current_marks = MarkStore::default();
        marks::save(&paths, &current_marks).unwrap();

        let before_config = fs::read(paths.config_file()).unwrap();
        let before_albums = fs::read(paths.albums_file()).unwrap();
        let before_marks = fs::read(paths.marks_file()).unwrap();

        let mut invalid = build_backup(&current_config, &current_albums, &current_marks, &FaceStore::default()).unwrap();
        invalid.exported_at = "fecha rota".to_string();
        assert!(restore_backup(
            &paths,
            &current_config,
            &current_albums,
            &current_marks,
            &FaceStore::default(),
            &invalid
        )
        .is_err());

        assert_eq!(fs::read(paths.config_file()).unwrap(), before_config);
        assert_eq!(fs::read(paths.albums_file()).unwrap(), before_albums);
        assert_eq!(fs::read(paths.marks_file()).unwrap(), before_marks);
        let pre_restore: Vec<_> = fs::read_dir(paths.config_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("pre-restore"))
            .collect();
        assert!(pre_restore.is_empty());
    }
}
