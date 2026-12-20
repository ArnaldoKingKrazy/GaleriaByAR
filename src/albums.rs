//! Álbumes virtuales no destructivos (`albums.json`).
//!
//! Un álbum es solo una lista de referencias `{ path, folder }`. Añadir, quitar
//! o borrar un álbum nunca mueve, copia ni duplica las fotos originales.
//!
//! Al consultar un álbum se comprueba en disco que exista la carpeta exacta y
//! el archivo exacto. Si falta alguno, la referencia se marca como no
//! disponible pero no se elimina del álbum ni se busca una ruta alternativa.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::is_clean_absolute;
use crate::paths::AppPaths;
use crate::storage;

pub const ALBUMS_VERSION: u32 = 1;
pub const MAX_ALBUM_NAME_CHARS: usize = 120;
const MAX_ALBUM_ID_CHARS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlbumItem {
    /// Ruta exacta del archivo original.
    pub path: PathBuf,
    /// Carpeta exacta que contiene el archivo (`path.parent()`).
    pub folder: PathBuf,
    pub added_at: String,
}

/// Referencia mínima que envía el cliente para añadir o quitar fotos.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhotoRef {
    pub path: PathBuf,
    pub folder: PathBuf,
}

impl From<&AlbumItem> for PhotoRef {
    fn from(item: &AlbumItem) -> Self {
        Self {
            path: item.path.clone(),
            folder: item.folder.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub items: Vec<AlbumItem>,
    /// Portada elegida a mano; si falta se usa la primera foto disponible.
    #[serde(default)]
    pub cover: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlbumStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub albums: Vec<Album>,
}

fn default_version() -> u32 {
    ALBUMS_VERSION
}

impl Default for AlbumStore {
    fn default() -> Self {
        Self {
            version: ALBUMS_VERSION,
            albums: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingReason {
    MissingFolder,
    MissingFile,
}

impl MissingReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::MissingFolder => "la carpeta ya no existe",
            Self::MissingFile => "el archivo ya no existe",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnavailableItem {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub reason: MissingReason,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AddOutcome {
    pub added: usize,
    pub duplicates: usize,
    pub unavailable: Vec<UnavailableItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumError {
    UnsupportedVersion(u32),
    InvalidAlbumId(String),
    UnknownAlbum(String),
    InvalidName(String),
    InvalidField(String),
    InvalidItem(String),
}

impl fmt::Display for AlbumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de álbumes no soportada: {version}")
            }
            Self::InvalidAlbumId(id) => write!(f, "identificador de álbum inválido: {id:?}"),
            Self::UnknownAlbum(id) => write!(f, "el álbum no existe: {id}"),
            Self::InvalidName(reason) => write!(f, "nombre de álbum inválido: {reason}"),
            Self::InvalidField(reason) => write!(f, "álbum inválido: {reason}"),
            Self::InvalidItem(reason) => write!(f, "referencia de foto inválida: {reason}"),
        }
    }
}

impl std::error::Error for AlbumError {}

/// Comprueba la existencia exacta de la carpeta y del archivo referenciados.
///
/// No canonicaliza ni busca alternativas: si la carpeta o el archivo cambian de
/// sitio, la referencia queda como ruta faltante.
pub fn check_reference(path: &Path, folder: &Path) -> Result<(), MissingReason> {
    if !folder.is_dir() {
        return Err(MissingReason::MissingFolder);
    }
    if path.parent() != Some(folder) || !path.is_file() {
        return Err(MissingReason::MissingFile);
    }
    Ok(())
}

pub fn item_missing_reason(item: &AlbumItem) -> Option<MissingReason> {
    check_reference(&item.path, &item.folder).err()
}

fn validate_album_id(id: &str) -> Result<(), AlbumError> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ALBUM_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(AlbumError::InvalidAlbumId(id.to_string()))
    }
}

fn normalize_name(name: &str) -> Result<String, AlbumError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AlbumError::InvalidName("no puede estar vacío".to_string()));
    }
    if trimmed.chars().count() > MAX_ALBUM_NAME_CHARS {
        return Err(AlbumError::InvalidName(format!(
            "no puede superar {MAX_ALBUM_NAME_CHARS} caracteres"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AlbumError::InvalidName(
            "no puede contener caracteres de control".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_timestamp(value: &str, field: &str) -> Result<(), AlbumError> {
    DateTime::parse_from_rfc3339(value)
        .map(|_| ())
        .map_err(|_| AlbumError::InvalidField(format!("{field} no es una fecha RFC 3339 válida")))
}

fn validate_item_shape(path: &Path, folder: &Path) -> Result<(), AlbumError> {
    if !is_clean_absolute(path) {
        return Err(AlbumError::InvalidItem(format!(
            "la ruta no es absoluta y limpia: {}",
            path.display()
        )));
    }
    if !is_clean_absolute(folder) {
        return Err(AlbumError::InvalidItem(format!(
            "la carpeta no es absoluta y limpia: {}",
            folder.display()
        )));
    }
    if path.parent() != Some(folder) {
        return Err(AlbumError::InvalidItem(format!(
            "la carpeta {} no es el directorio padre exacto de {}",
            folder.display(),
            path.display()
        )));
    }
    Ok(())
}

impl AlbumStore {
    pub fn validate(&self) -> Result<(), AlbumError> {
        if self.version != ALBUMS_VERSION {
            return Err(AlbumError::UnsupportedVersion(self.version));
        }

        let mut album_ids = HashSet::new();
        for album in &self.albums {
            validate_album_id(&album.id)?;
            if !album_ids.insert(album.id.as_str()) {
                return Err(AlbumError::InvalidField(format!(
                    "identificador de álbum duplicado: {}",
                    album.id
                )));
            }
            if album.name.trim().is_empty()
                || album.name.trim() != album.name
                || album.name.chars().count() > MAX_ALBUM_NAME_CHARS
                || album.name.chars().any(char::is_control)
            {
                return Err(AlbumError::InvalidField(format!(
                    "nombre inválido en el álbum {}",
                    album.id
                )));
            }
            validate_timestamp(&album.created_at, "created_at")?;
            validate_timestamp(&album.updated_at, "updated_at")?;
            if let Some(cover) = &album.cover {
                if !is_clean_absolute(cover) {
                    return Err(AlbumError::InvalidField(format!(
                        "la portada no es una ruta absoluta y limpia: {}",
                        cover.display()
                    )));
                }
            }

            let mut item_keys = HashSet::new();
            for item in &album.items {
                validate_item_shape(&item.path, &item.folder)?;
                validate_timestamp(&item.added_at, "added_at")?;
                if !item_keys.insert(item.path.as_path()) {
                    return Err(AlbumError::InvalidItem(format!(
                        "foto duplicada en el álbum {}: {}",
                        album.id,
                        item.path.display()
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, album_id: &str) -> Option<&Album> {
        self.albums.iter().find(|album| album.id == album_id)
    }

    pub fn contains_album(&self, album_id: &str) -> bool {
        self.albums.iter().any(|album| album.id == album_id)
    }

    pub fn create(&mut self, name: &str, now: &str) -> Result<&Album, AlbumError> {
        let name = normalize_name(name)?;
        validate_timestamp(now, "created_at")?;
        let album = Album {
            id: Uuid::new_v4().to_string(),
            name,
            created_at: now.to_string(),
            updated_at: now.to_string(),
            items: Vec::new(),
            cover: None,
        };
        self.albums.push(album);
        Ok(self.albums.last().expect("se acaba de insertar el álbum"))
    }

    pub fn rename(&mut self, album_id: &str, name: &str, now: &str) -> Result<&Album, AlbumError> {
        let name = normalize_name(name)?;
        validate_timestamp(now, "updated_at")?;
        let album = self
            .albums
            .iter_mut()
            .find(|album| album.id == album_id)
            .ok_or_else(|| AlbumError::UnknownAlbum(album_id.to_string()))?;
        album.name = name;
        album.updated_at = now.to_string();
        Ok(album)
    }

    /// Fija (o quita, con `None`) la portada manual del álbum. Debe ser una
    /// foto que ya pertenezca al álbum.
    pub fn set_cover(
        &mut self,
        album_id: &str,
        cover: Option<PathBuf>,
        now: &str,
    ) -> Result<(), AlbumError> {
        validate_timestamp(now, "updated_at")?;
        if let Some(path) = &cover {
            if !is_clean_absolute(path) {
                return Err(AlbumError::InvalidField(format!(
                    "la portada no es una ruta absoluta y limpia: {}",
                    path.display()
                )));
            }
        }
        let album = self
            .albums
            .iter_mut()
            .find(|album| album.id == album_id)
            .ok_or_else(|| AlbumError::UnknownAlbum(album_id.to_string()))?;
        if let Some(path) = &cover {
            if !album.items.iter().any(|item| &item.path == path) {
                return Err(AlbumError::InvalidField(format!(
                    "la portada debe ser una foto del álbum: {}",
                    path.display()
                )));
            }
        }
        album.cover = cover;
        album.updated_at = now.to_string();
        Ok(())
    }

    pub fn delete(&mut self, album_id: &str) -> Result<Album, AlbumError> {
        let index = self
            .albums
            .iter()
            .position(|album| album.id == album_id)
            .ok_or_else(|| AlbumError::UnknownAlbum(album_id.to_string()))?;
        Ok(self.albums.remove(index))
    }

    /// Añade referencias nuevas verificando que el archivo exista en ese
    /// momento. Las rutas ausentes o duplicadas se omiten y se informa de ello.
    pub fn add_items(
        &mut self,
        album_id: &str,
        refs: &[PhotoRef],
        now: &str,
    ) -> Result<AddOutcome, AlbumError> {
        validate_timestamp(now, "updated_at")?;
        let album = self
            .albums
            .iter_mut()
            .find(|album| album.id == album_id)
            .ok_or_else(|| AlbumError::UnknownAlbum(album_id.to_string()))?;

        let mut outcome = AddOutcome::default();
        let mut seen: HashSet<PathBuf> = album.items.iter().map(|item| item.path.clone()).collect();

        for photo_ref in refs {
            validate_item_shape(&photo_ref.path, &photo_ref.folder)?;
            if seen.contains(&photo_ref.path) {
                outcome.duplicates += 1;
                continue;
            }
            if let Err(reason) = check_reference(&photo_ref.path, &photo_ref.folder) {
                outcome.unavailable.push(UnavailableItem {
                    path: photo_ref.path.clone(),
                    folder: photo_ref.folder.clone(),
                    reason,
                });
                continue;
            }
            seen.insert(photo_ref.path.clone());
            album.items.push(AlbumItem {
                path: photo_ref.path.clone(),
                folder: photo_ref.folder.clone(),
                added_at: now.to_string(),
            });
            outcome.added += 1;
        }

        if outcome.added > 0 {
            album.updated_at = now.to_string();
        }
        Ok(outcome)
    }

    /// Quita solo referencias del álbum. Nunca toca los archivos originales.
    pub fn remove_items(
        &mut self,
        album_id: &str,
        refs: &[PhotoRef],
        now: &str,
    ) -> Result<usize, AlbumError> {
        validate_timestamp(now, "updated_at")?;
        let album = self
            .albums
            .iter_mut()
            .find(|album| album.id == album_id)
            .ok_or_else(|| AlbumError::UnknownAlbum(album_id.to_string()))?;

        let before = album.items.len();
        album.items.retain(|item| {
            !refs
                .iter()
                .any(|r| r.path == item.path && r.folder == item.folder)
        });
        let removed = before - album.items.len();
        if removed > 0 {
            // Si la portada era una foto que se acaba de quitar, se vuelve a
            // la portada automática.
            if album
                .cover
                .as_ref()
                .is_some_and(|cover| !album.items.iter().any(|item| &item.path == cover))
            {
                album.cover = None;
            }
            album.updated_at = now.to_string();
        }
        Ok(removed)
    }
}

pub struct LoadedAlbums {
    pub store: AlbumStore,
    pub warning: Option<String>,
}

pub fn load_or_init(paths: &AppPaths) -> io::Result<LoadedAlbums> {
    let file = paths.albums_file();
    match storage::read_json::<AlbumStore>(&file) {
        Ok(Some(store)) => match store.validate() {
            Ok(()) => Ok(LoadedAlbums {
                store,
                warning: None,
            }),
            Err(error) => recover_invalid(paths, error.to_string()),
        },
        Ok(None) => {
            let store = AlbumStore::default();
            save(paths, &store)?;
            Ok(LoadedAlbums {
                store,
                warning: None,
            })
        }
        Err(error) => recover_invalid(paths, error.to_string()),
    }
}

fn recover_invalid(paths: &AppPaths, reason: String) -> io::Result<LoadedAlbums> {
    let moved = storage::preserve_invalid_file(&paths.albums_file())?;
    let store = AlbumStore::default();
    save(paths, &store)?;
    let warning = match moved {
        Some(backup) => format!(
            "albums.json no era válido ({reason}); se conservó como {} y se creó un almacén vacío",
            backup.display()
        ),
        None => format!("albums.json no era válido ({reason}); se creó un almacén vacío"),
    };
    Ok(LoadedAlbums {
        store,
        warning: Some(warning),
    })
}

pub fn save(paths: &AppPaths, store: &AlbumStore) -> io::Result<()> {
    store
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    storage::atomic_write_json(&paths.albums_file(), store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NOW: &str = "2026-12-17T10:00:00Z";
    const LATER: &str = "2026-12-17T10:05:00Z";

    fn write_photo(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, b"foto de prueba").unwrap();
        (path, dir.to_path_buf())
    }

    fn photo_ref(path: &Path) -> PhotoRef {
        PhotoRef {
            path: path.to_path_buf(),
            folder: path.parent().unwrap().to_path_buf(),
        }
    }

    #[test]
    fn manual_cover_must_belong_to_the_album_and_clears_on_removal() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("fotos");
        let (first, _) = write_photo(&folder, "a.jpg");
        let (second, _) = write_photo(&folder, "b.jpg");
        let mut store = AlbumStore::default();
        let id = store.create("Álbum", NOW).unwrap().id.clone();
        store.add_items(&id, &[photo_ref(&first)], NOW).unwrap();

        assert!(store.set_cover(&id, Some(second.clone()), NOW).is_err());
        store.set_cover(&id, Some(first.clone()), NOW).unwrap();
        assert_eq!(store.get(&id).unwrap().cover, Some(first.clone()));
        assert_eq!(store.get(&id).unwrap().updated_at, NOW);

        store
            .remove_items(&id, &[photo_ref(&first)], LATER)
            .unwrap();
        assert_eq!(store.get(&id).unwrap().cover, None);
        store.set_cover(&id, None, NOW).unwrap();
        assert!(store.set_cover("no-existe", None, NOW).is_err());
    }

    #[test]
    fn create_rename_and_delete_album() {
        let mut store = AlbumStore::default();
        let id = store.create("  Verano 2026  ", NOW).unwrap().id.clone();
        assert!(store.get(&id).is_some());
        assert_eq!(store.get(&id).unwrap().name, "Verano 2026");

        let renamed = store.rename(&id, "Vacaciones", LATER).unwrap();
        assert_eq!(renamed.name, "Vacaciones");
        assert_eq!(renamed.created_at, NOW);
        assert_eq!(renamed.updated_at, LATER);

        let deleted = store.delete(&id).unwrap();
        assert_eq!(deleted.name, "Vacaciones");
        assert!(store.get(&id).is_none());
        assert!(matches!(
            store.delete(&id),
            Err(AlbumError::UnknownAlbum(_))
        ));
    }

    #[test]
    fn rejects_invalid_names() {
        let mut store = AlbumStore::default();
        assert!(store.create("   ", NOW).is_err());
        assert!(store.create("linea\nrota", NOW).is_err());
        assert!(store
            .create(&"x".repeat(MAX_ALBUM_NAME_CHARS + 1), NOW)
            .is_err());
        let long_but_ok = "é".repeat(MAX_ALBUM_NAME_CHARS);
        assert!(store.create(&long_but_ok, NOW).is_ok());
    }

    #[test]
    fn add_items_is_non_destructive_and_skips_duplicates_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (photo, _) = write_photo(&dir.path().join("fotos"), "a.jpg");
        let mut store = AlbumStore::default();
        let id = store.create("Álbum", NOW).unwrap().id.clone();

        let refs = vec![
            photo_ref(&photo),
            photo_ref(&photo),
            PhotoRef {
                path: dir.path().join("fotos/no-existe.jpg"),
                folder: dir.path().join("fotos"),
            },
        ];
        let outcome = store.add_items(&id, &refs, LATER).unwrap();
        assert_eq!(outcome.added, 1);
        assert_eq!(outcome.duplicates, 1);
        assert_eq!(outcome.unavailable.len(), 1);
        assert_eq!(outcome.unavailable[0].reason, MissingReason::MissingFile);

        // El original sigue exactamente donde estaba y con el mismo contenido.
        assert_eq!(fs::read(&photo).unwrap(), b"foto de prueba");
        let album = store.get(&id).unwrap();
        assert_eq!(album.items.len(), 1);
        assert_eq!(album.items[0].path, photo);
        assert_eq!(album.items[0].folder, photo.parent().unwrap());
        assert_eq!(album.updated_at, LATER);

        let again = store.add_items(&id, &[photo_ref(&photo)], NOW).unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(again.duplicates, 1);
    }

    #[test]
    fn missing_files_are_marked_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("fotos");
        let (photo, _) = write_photo(&folder, "a.jpg");
        let mut store = AlbumStore::default();
        let id = store.create("Álbum", NOW).unwrap().id.clone();
        store.add_items(&id, &[photo_ref(&photo)], NOW).unwrap();

        let item = &store.get(&id).unwrap().items[0];
        assert_eq!(item_missing_reason(item), None);

        fs::remove_file(&photo).unwrap();
        let item = &store.get(&id).unwrap().items[0];
        assert_eq!(item_missing_reason(item), Some(MissingReason::MissingFile));

        fs::remove_dir(&folder).unwrap();
        let item = &store.get(&id).unwrap().items[0];
        assert_eq!(
            item_missing_reason(item),
            Some(MissingReason::MissingFolder)
        );
        assert_eq!(store.get(&id).unwrap().items.len(), 1);
    }

    #[test]
    fn move_is_not_followed_and_is_reported_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("fotos");
        let (photo, _) = write_photo(&folder, "a.jpg");
        let mut store = AlbumStore::default();
        let id = store.create("Álbum", NOW).unwrap().id.clone();
        store.add_items(&id, &[photo_ref(&photo)], NOW).unwrap();

        let moved = dir.path().join("otra-carpeta").join("a.jpg");
        fs::create_dir_all(moved.parent().unwrap()).unwrap();
        fs::rename(&photo, &moved).unwrap();

        assert_eq!(
            item_missing_reason(&store.get(&id).unwrap().items[0]),
            Some(MissingReason::MissingFile)
        );
        assert!(moved.exists());
    }

    #[test]
    fn remove_items_only_removes_references() {
        let dir = tempfile::tempdir().unwrap();
        let (photo, _) = write_photo(&dir.path().join("fotos"), "a.jpg");
        let mut store = AlbumStore::default();
        let id = store.create("Álbum", NOW).unwrap().id.clone();
        store.add_items(&id, &[photo_ref(&photo)], NOW).unwrap();

        let removed = store
            .remove_items(&id, &[photo_ref(&photo)], LATER)
            .unwrap();
        assert_eq!(removed, 1);
        assert!(store.get(&id).unwrap().items.is_empty());
        assert!(photo.exists(), "quitar del álbum no debe tocar el archivo");
    }

    #[test]
    fn validation_rejects_parent_mismatch_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("fotos");
        let (photo, _) = write_photo(&folder, "a.jpg");
        let other_folder = dir.path().join("otra");
        fs::create_dir_all(&other_folder).unwrap();

        let bad_item = AlbumItem {
            path: photo.clone(),
            folder: other_folder,
            added_at: NOW.to_string(),
        };
        let mut store = AlbumStore::default();
        store.albums.push(Album {
            id: "album-1".to_string(),
            name: "Álbum".to_string(),
            created_at: NOW.to_string(),
            updated_at: NOW.to_string(),
            items: vec![bad_item],
            cover: None,
        });
        assert!(matches!(store.validate(), Err(AlbumError::InvalidItem(_))));

        let good_item = AlbumItem {
            path: photo.clone(),
            folder: photo.parent().unwrap().to_path_buf(),
            added_at: NOW.to_string(),
        };
        store.albums[0].items = vec![good_item.clone(), good_item];
        assert!(matches!(store.validate(), Err(AlbumError::InvalidItem(_))));
    }

    #[test]
    fn full_album_roundtrip_and_corrupt_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        let (photo, _) = write_photo(&dir.path().join("fotos"), "a.jpg");

        let loaded = load_or_init(&paths).unwrap();
        assert!(loaded.warning.is_none());
        let mut store = loaded.store;
        let id = store.create("Álbum", NOW).unwrap().id.clone();
        store.add_items(&id, &[photo_ref(&photo)], NOW).unwrap();
        save(&paths, &store).unwrap();

        let reloaded = load_or_init(&paths).unwrap();
        assert_eq!(reloaded.store, store);

        fs::write(paths.albums_file(), b"no es json").unwrap();
        let recovered = load_or_init(&paths).unwrap();
        assert!(recovered.warning.is_some());
        assert!(recovered.store.albums.is_empty());
        assert!(paths.albums_file().exists());
    }
}
