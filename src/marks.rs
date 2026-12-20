//! Favoritos, estrellas y etiquetas por foto (`marks.json`).
//!
//! Se guardan aparte de la biblioteca: nunca se escribe nada en las fotos.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::is_clean_absolute;
use crate::paths::AppPaths;
use crate::storage;

pub const MARKS_VERSION: u32 = 1;
pub const MAX_TAGS: usize = 50;
pub const MAX_TAG_CHARS: usize = 40;

fn default_version() -> u32 {
    MARKS_VERSION
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mark {
    pub favorite: bool,
    /// Estrellas de 0 a 5 (0 = ninguna).
    pub rating: u8,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl Mark {
    pub fn is_empty(&self) -> bool {
        !self.favorite && self.rating == 0 && self.tags.is_empty()
    }

    /// Recorta las etiquetas, quita vacías y duplicadas (sin distinguir
    /// mayúsculas) y valida el resultado.
    pub fn normalized(mut self) -> Result<Self, MarkError> {
        if self.rating > 5 {
            return Err(MarkError::Invalid(
                "la puntuación debe estar entre 0 y 5 estrellas".to_string(),
            ));
        }
        let mut tags: Vec<String> = Vec::new();
        for tag in self.tags {
            if tag.trim().is_empty() {
                continue;
            }
            let tag = normalize_tag(&tag)?;
            if tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                continue;
            }
            tags.push(tag);
        }
        if tags.len() > MAX_TAGS {
            return Err(MarkError::Invalid(format!(
                "una foto puede tener como máximo {MAX_TAGS} etiquetas"
            )));
        }
        tags.sort_by_key(|tag| tag.to_lowercase());
        self.tags = tags;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub marks: BTreeMap<PathBuf, Mark>,
    /// Etiquetas conocidas aunque aún no estén asignadas a ninguna foto.
    #[serde(default)]
    pub known_tags: Vec<String>,
}

impl Default for MarkStore {
    fn default() -> Self {
        Self {
            version: MARKS_VERSION,
            marks: BTreeMap::new(),
            known_tags: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkError {
    UnsupportedVersion(u32),
    InvalidPath(PathBuf),
    Invalid(String),
}

impl fmt::Display for MarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de marcadores no soportada: {version}")
            }
            Self::InvalidPath(path) => {
                write!(f, "ruta de marcador no válida: {}", path.display())
            }
            Self::Invalid(reason) => write!(f, "marcador inválido: {reason}"),
        }
    }
}

impl std::error::Error for MarkError {}

impl MarkStore {
    pub fn validate(&self) -> Result<(), MarkError> {
        if self.version != MARKS_VERSION {
            return Err(MarkError::UnsupportedVersion(self.version));
        }
        for (path, mark) in &self.marks {
            if !is_clean_absolute(path) {
                return Err(MarkError::InvalidPath(path.clone()));
            }
            mark.clone().normalized()?;
        }
        let mut seen = std::collections::HashSet::new();
        for tag in &self.known_tags {
            let normalized = normalize_tag(tag)?;
            if !seen.insert(normalized.to_lowercase()) {
                return Err(MarkError::Invalid(format!(
                    "etiqueta duplicada en el registro: {normalized}"
                )));
            }
        }
        Ok(())
    }

    /// Renombra una etiqueta en el registro y en todas las fotos. Si el
    /// destino ya existe se fusionan. Devuelve `false` si el origen no existe.
    pub fn rename_tag(&mut self, from: &str, to: &str) -> Result<bool, MarkError> {
        let from = from.trim();
        let to = normalize_tag(to)?;
        let existed = self
            .known_tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(from))
            || self
                .marks
                .values()
                .any(|mark| mark.tags.iter().any(|tag| tag.eq_ignore_ascii_case(from)));
        if !existed {
            return Ok(false);
        }
        self.known_tags
            .retain(|tag| !tag.eq_ignore_ascii_case(from));
        for mark in self.marks.values_mut() {
            if !mark.tags.iter().any(|tag| tag.eq_ignore_ascii_case(from)) {
                continue;
            }
            for tag in &mut mark.tags {
                if tag.eq_ignore_ascii_case(from) {
                    *tag = to.clone();
                }
            }
            let mut seen = HashSet::new();
            mark.tags.retain(|tag| seen.insert(tag.to_lowercase()));
            mark.tags.sort_by_key(|tag| tag.to_lowercase());
        }
        self.register_tags([to]);
        self.marks.retain(|_, mark| !mark.is_empty());
        Ok(true)
    }

    /// Elimina una etiqueta del registro y de todas las fotos.
    pub fn remove_tag(&mut self, name: &str) -> bool {
        let name = name.trim();
        let before = self.known_tags.len();
        self.known_tags
            .retain(|tag| !tag.eq_ignore_ascii_case(name));
        let mut changed = self.known_tags.len() != before;
        for mark in self.marks.values_mut() {
            let len = mark.tags.len();
            mark.tags.retain(|tag| !tag.eq_ignore_ascii_case(name));
            if mark.tags.len() != len {
                changed = true;
            }
        }
        self.marks.retain(|_, mark| !mark.is_empty());
        changed
    }

    /// Añade etiquetas al registro (sin duplicar mayúsculas/minúsculas).
    pub fn register_tags<I: IntoIterator<Item = String>>(&mut self, tags: I) {
        for tag in tags {
            let Ok(tag) = normalize_tag(&tag) else {
                continue;
            };
            if !self
                .known_tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                self.known_tags.push(tag);
            }
        }
        self.known_tags.sort_by_key(|tag| tag.to_lowercase());
    }

    pub fn get(&self, path: &Path) -> Option<&Mark> {
        self.marks.get(path)
    }

    /// Guarda el marcador; si queda vacío (sin favorito, estrellas ni
    /// etiquetas) se elimina para no acumular entradas inútiles.
    pub fn set(&mut self, path: PathBuf, mark: Mark) {
        if mark.is_empty() {
            self.marks.remove(&path);
        } else {
            self.marks.insert(path, mark);
        }
    }
}

/// Valida y recorta una etiqueta.
pub fn normalize_tag(tag: &str) -> Result<String, MarkError> {
    let tag = tag.trim().to_string();
    if tag.is_empty() {
        return Err(MarkError::Invalid(
            "la etiqueta no puede estar vacía".to_string(),
        ));
    }
    if tag.chars().count() > MAX_TAG_CHARS {
        return Err(MarkError::Invalid(format!(
            "cada etiqueta puede tener como máximo {MAX_TAG_CHARS} caracteres"
        )));
    }
    if tag.chars().any(char::is_control) {
        return Err(MarkError::Invalid(
            "las etiquetas no admiten caracteres de control".to_string(),
        ));
    }
    Ok(tag)
}

pub struct LoadedMarks {
    pub store: MarkStore,
    pub warning: Option<String>,
}

pub fn load_or_init(paths: &AppPaths) -> io::Result<LoadedMarks> {
    let file = paths.marks_file();
    match storage::read_json::<MarkStore>(&file) {
        Ok(Some(store)) => match store.validate() {
            Ok(()) => Ok(LoadedMarks {
                store,
                warning: None,
            }),
            Err(error) => recover_invalid(paths, error.to_string()),
        },
        Ok(None) => {
            let store = MarkStore::default();
            save(paths, &store)?;
            Ok(LoadedMarks {
                store,
                warning: None,
            })
        }
        Err(error) => recover_invalid(paths, error.to_string()),
    }
}

fn recover_invalid(paths: &AppPaths, reason: String) -> io::Result<LoadedMarks> {
    let moved = storage::preserve_invalid_file(&paths.marks_file())?;
    let store = MarkStore::default();
    save(paths, &store)?;
    let warning = match moved {
        Some(backup) => format!(
            "marks.json no era válido ({reason}); se conservó como {} y se creó un almacén vacío",
            backup.display()
        ),
        None => format!("marks.json no era válido ({reason}); se creó un almacén vacío"),
    };
    Ok(LoadedMarks {
        store,
        warning: Some(warning),
    })
}

pub fn save(paths: &AppPaths, store: &MarkStore) -> io::Result<()> {
    store
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    storage::atomic_write_json(&paths.marks_file(), store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_tags_and_validates_ranges() {
        let mark = Mark {
            favorite: true,
            rating: 3,
            tags: vec![
                "  Familia ".to_string(),
                "familia".to_string(),
                "".to_string(),
                "viaje".to_string(),
            ],
        }
        .normalized()
        .unwrap();
        assert_eq!(mark.tags, vec!["Familia", "viaje"]);
        assert!(!mark.is_empty());

        assert!(Mark {
            rating: 9,
            ..Default::default()
        }
        .normalized()
        .is_err());
        assert!(Mark {
            tags: vec!["x".repeat(MAX_TAG_CHARS + 1)],
            ..Default::default()
        }
        .normalized()
        .is_err());
    }

    #[test]
    fn empty_marks_are_removed_and_store_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        paths.ensure().unwrap();
        let mut store = MarkStore::default();
        let photo = PathBuf::from("/fotos/a.jpg");
        store.set(
            photo.clone(),
            Mark {
                favorite: true,
                rating: 4,
                tags: vec!["playa".to_string()],
            },
        );
        save(&paths, &store).unwrap();
        let loaded = load_or_init(&paths).unwrap();
        assert_eq!(loaded.store, store);
        assert_eq!(loaded.store.get(&photo).unwrap().rating, 4);

        store.set(photo.clone(), Mark::default());
        assert!(store.get(&photo).is_none());

        let invalid = MarkStore {
            version: 99,
            marks: BTreeMap::new(),
            known_tags: Vec::new(),
        };
        assert!(invalid.validate().is_err());
        let invalid = MarkStore {
            version: MARKS_VERSION,
            marks: BTreeMap::from([(PathBuf::from("relativa.jpg"), Mark::default())]),
            known_tags: Vec::new(),
        };
        assert!(invalid.validate().is_err());

        let mut store = MarkStore::default();
        store.register_tags(vec![
            "Verano".to_string(),
            "verano".to_string(),
            " playa ".to_string(),
        ]);
        assert_eq!(store.known_tags, vec!["playa", "Verano"]);
        store.validate().unwrap();

        // Renombrar actualiza también las fotos; borrar limpia las vacías.
        let photo = PathBuf::from("/fotos/a.jpg");
        store.set(
            photo.clone(),
            Mark {
                rating: 2,
                tags: vec!["Verano".to_string()],
                ..Default::default()
            },
        );
        assert!(store.rename_tag("verano", "vacaciones").unwrap());
        assert_eq!(store.get(&photo).unwrap().tags, vec!["vacaciones"]);
        assert!(store.known_tags.iter().any(|tag| tag == "vacaciones"));
        assert!(!store.rename_tag("no-existe", "otra").unwrap());
        assert!(store.remove_tag("vacaciones"));
        assert!(store.get(&photo).unwrap().tags.is_empty());
        assert_eq!(store.get(&photo).unwrap().rating, 2);
        assert!(!store.remove_tag("vacaciones"));
    }
}
