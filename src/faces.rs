//! Rostros detectados por foto y personas asignadas (`faces.json`).
//!
//! Igual que los marcadores, se guarda aparte de la biblioteca: nunca se
//! escribe nada en las fotos. Los vectores de reconocimiento viven en una
//! caché regenerable (`face-embeddings.json`) porque se pueden recalcular.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::config::is_clean_absolute;
use crate::paths::AppPaths;
use crate::storage;

pub const FACES_VERSION: u32 = 1;
/// Versión del formato de vectores; al cambiar el modelo se descarta la caché.
pub const EMBEDDING_VERSION: u32 = 2;
pub const MAX_PERSON_CHARS: usize = 40;
/// Similitud coseno mínima para considerar dos caras de la misma persona.
pub const CLUSTER_THRESHOLD: f32 = 0.5;

fn default_version() -> u32 {
    FACES_VERSION
}

/// Una cara detectada dentro de una foto (caja en píxeles de la imagen).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceRecord {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub score: f32,
    /// Persona asignada manualmente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

/// Resultado de analizar una foto, con la clave de frescura del archivo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceEntry {
    pub mtime: u64,
    pub size: u64,
    #[serde(default)]
    pub faces: Vec<FaceRecord>,
}

impl FaceEntry {
    pub fn is_fresh(&self, metadata: &fs::Metadata) -> bool {
        let (mtime, size) = file_stamp(metadata);
        self.size == size && self.mtime == mtime
    }
}

/// Clave de frescura de un archivo: fecha de modificación (segundos) y tamaño.
pub fn file_stamp(metadata: &fs::Metadata) -> (u64, u64) {
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    (mtime, metadata.len())
}

/// Cara elegida a mano como avatar de una persona.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceCoverRef {
    pub path: PathBuf,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaceStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub faces: BTreeMap<PathBuf, FaceEntry>,
    /// Avatar elegido a mano por persona (clave en minúsculas).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub covers: BTreeMap<String, FaceCoverRef>,
}

impl Default for FaceStore {
    fn default() -> Self {
        Self {
            version: FACES_VERSION,
            faces: BTreeMap::new(),
            covers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceError {
    UnsupportedVersion(u32),
    InvalidPath(PathBuf),
    Invalid(String),
}

impl fmt::Display for FaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de rostros no soportada: {version}")
            }
            Self::InvalidPath(path) => write!(f, "ruta de rostros no válida: {}", path.display()),
            Self::Invalid(reason) => write!(f, "rostro inválido: {reason}"),
        }
    }
}

impl std::error::Error for FaceError {}

impl FaceStore {
    pub fn validate(&self) -> Result<(), FaceError> {
        if self.version != FACES_VERSION {
            return Err(FaceError::UnsupportedVersion(self.version));
        }
        for (name, cover) in &self.covers {
            normalize_person(name)?;
            if !is_clean_absolute(&cover.path) {
                return Err(FaceError::InvalidPath(cover.path.clone()));
            }
        }
        for (path, entry) in &self.faces {
            if !is_clean_absolute(path) {
                return Err(FaceError::InvalidPath(path.clone()));
            }
            if entry.faces.len() > 500 {
                return Err(FaceError::Invalid(format!(
                    "demasiadas caras en {}",
                    path.display()
                )));
            }
            for face in &entry.faces {
                if face.width == 0 || face.height == 0 {
                    return Err(FaceError::Invalid(
                        "la caja de una cara no puede estar vacía".to_string(),
                    ));
                }
                if !face.score.is_finite() || face.score < 0.0 || face.score > 1.0 {
                    return Err(FaceError::Invalid(
                        "la confianza de una cara debe estar entre 0 y 1".to_string(),
                    ));
                }
                if let Some(person) = &face.person {
                    normalize_person(person)?;
                }
            }
        }
        Ok(())
    }

    pub fn entry(&self, path: &Path) -> Option<&FaceEntry> {
        self.faces.get(path)
    }

    /// Guarda el análisis de una foto. Las fotos sin caras también se
    /// guardan: así no se vuelven a analizar en cada apertura.
    pub fn set_entry(&mut self, path: PathBuf, entry: FaceEntry) {
        self.faces.insert(path, entry);
    }

    /// Renombra una persona en todas las caras. Si el destino existe se fusiona.
    /// Devuelve las caras afectadas o `None` si el origen no existe.
    pub fn rename_person(&mut self, from: &str, to: &str) -> Result<Option<usize>, FaceError> {
        let from = from.trim();
        let to = normalize_person(to)?;
        let mut changed = 0;
        for entry in self.faces.values_mut() {
            for face in &mut entry.faces {
                if let Some(person) = &face.person {
                    if person.eq_ignore_ascii_case(from) {
                        face.person = Some(to.clone());
                        changed += 1;
                    }
                }
            }
        }
        if let Some(cover) = self.covers.remove(&from.to_lowercase()) {
            self.covers.entry(to.to_lowercase()).or_insert(cover);
        }
        Ok((changed > 0).then_some(changed))
    }

    /// Quita el nombre a todas las caras de una persona.
    pub fn clear_person(&mut self, name: &str) -> usize {
        let name = name.trim();
        self.covers.remove(&name.to_lowercase());
        let mut changed = 0;
        for entry in self.faces.values_mut() {
            for face in &mut entry.faces {
                if face
                    .person
                    .as_deref()
                    .is_some_and(|person| person.eq_ignore_ascii_case(name))
                {
                    face.person = None;
                    changed += 1;
                }
            }
        }
        changed
    }

    /// Nombres de personas asignadas, sin duplicados.
    pub fn person_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for entry in self.faces.values() {
            for face in &entry.faces {
                if let Some(person) = &face.person {
                    if !names.iter().any(|name| name.eq_ignore_ascii_case(person)) {
                        names.push(person.clone());
                    }
                }
            }
        }
        names.sort_by_key(|name| name.to_lowercase());
        names
    }

    /// Avatar manual de una persona, si lo tiene.
    pub fn person_cover(&self, name: &str) -> Option<&FaceCoverRef> {
        self.covers.get(&name.to_lowercase())
    }

    pub fn set_person_cover(
        &mut self,
        name: &str,
        path: PathBuf,
        index: usize,
    ) -> Result<(), FaceError> {
        let name = normalize_person(name)?;
        if !is_clean_absolute(&path) {
            return Err(FaceError::InvalidPath(path));
        }
        self.covers
            .insert(name.to_lowercase(), FaceCoverRef { path, index });
        Ok(())
    }

    pub fn clear_person_cover(&mut self, name: &str) -> bool {
        self.covers.remove(&name.to_lowercase()).is_some()
    }

    /// Caras con persona de una foto concreta, con su índice.
    pub fn photo_person_faces(&self, path: &Path, name: &str) -> Vec<usize> {
        self.faces
            .get(path)
            .map(|entry| {
                entry
                    .faces
                    .iter()
                    .enumerate()
                    .filter(|(_, face)| {
                        face.person
                            .as_deref()
                            .is_some_and(|person| person.eq_ignore_ascii_case(name))
                    })
                    .map(|(index, _)| index)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Descarta caras concretas (por ruta e índice) conservando la entrada:
    /// la foto sigue marcada como analizada y el grupo no reaparece.
    pub fn remove_faces(&mut self, members: &[(PathBuf, usize)]) -> usize {
        let mut by_path: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
        for (path, index) in members {
            by_path.entry(path.clone()).or_default().push(*index);
        }
        let mut removed = 0;
        for (path, mut indices) in by_path {
            indices.sort_unstable();
            indices.dedup();
            if let Some(entry) = self.faces.get_mut(&path) {
                for index in indices.into_iter().rev() {
                    if index < entry.faces.len() {
                        entry.faces.remove(index);
                        removed += 1;
                    }
                }
            }
        }
        removed
    }

    /// Asigna un nombre a las caras indicadas (por ruta e índice).
    pub fn assign(&mut self, name: &str, members: &[(PathBuf, usize)]) -> Result<usize, FaceError> {
        let name = normalize_person(name)?;
        let mut changed = 0;
        for (path, index) in members {
            if let Some(face) = self
                .faces
                .get_mut(path)
                .and_then(|entry| entry.faces.get_mut(*index))
            {
                face.person = Some(name.clone());
                changed += 1;
            }
        }
        Ok(changed)
    }

    /// Caras con persona de una foto concreta.
    pub fn photo_people(&self, path: &Path) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(entry) = self.faces.get(path) {
            for face in &entry.faces {
                if let Some(person) = &face.person {
                    if !names.iter().any(|name| name.eq_ignore_ascii_case(person)) {
                        names.push(person.clone());
                    }
                }
            }
        }
        names
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceCover {
    pub path: PathBuf,
    pub index: usize,
    pub mtime: u64,
}

/// Valida y recorta un nombre de persona.
pub fn normalize_person(name: &str) -> Result<String, FaceError> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(FaceError::Invalid(
            "el nombre de la persona no puede estar vacío".to_string(),
        ));
    }
    if name.chars().count() > MAX_PERSON_CHARS {
        return Err(FaceError::Invalid(format!(
            "un nombre de persona puede tener como máximo {MAX_PERSON_CHARS} caracteres"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(FaceError::Invalid(
            "los nombres no admiten caracteres de control".to_string(),
        ));
    }
    Ok(name)
}

// ---------------------------------------------------------------------------
// Caché de embeddings (regenerable)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingCache {
    pub version: u32,
    pub entries: BTreeMap<PathBuf, EmbeddingEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingEntry {
    pub mtime: u64,
    pub size: u64,
    /// Un vector L2-normalizado por cara, en el mismo orden que `FaceEntry`.
    #[serde(default)]
    pub vectors: Vec<Vec<f32>>,
}

impl EmbeddingCache {
    pub fn fresh_vectors(&self, path: &Path, entry: &FaceEntry) -> Option<&[Vec<f32>]> {
        let cached = self.entries.get(path)?;
        if cached.mtime != entry.mtime || cached.size != entry.size {
            return None;
        }
        Some(&cached.vectors)
    }

    /// ¿Hay vectores frescos para este archivo?
    pub fn is_fresh(&self, path: &Path, metadata: &fs::Metadata) -> bool {
        let (mtime, size) = file_stamp(metadata);
        self.entries
            .get(path)
            .is_some_and(|cached| cached.mtime == mtime && cached.size == size)
    }

    /// Descarta los vectores de las caras indicadas (mismos índices que el almacén).
    pub fn remove_faces(&mut self, members: &[(PathBuf, usize)]) {
        let mut by_path: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
        for (path, index) in members {
            by_path.entry(path.clone()).or_default().push(*index);
        }
        for (path, mut indices) in by_path {
            indices.sort_unstable();
            indices.dedup();
            if let Some(entry) = self.entries.get_mut(&path) {
                for index in indices.into_iter().rev() {
                    if index < entry.vectors.len() {
                        entry.vectors.remove(index);
                    }
                }
            }
        }
    }

    /// Inutiliza los vectores de caras concretas sin cambiar sus índices:
    /// esas caras dejan de agruparse con las demás.
    pub fn detach_faces(&mut self, members: &[(PathBuf, usize)]) {
        for (path, index) in members {
            if let Some(entry) = self.entries.get_mut(path) {
                if let Some(vector) = entry.vectors.get_mut(*index) {
                    for value in vector.iter_mut() {
                        *value = 0.0;
                    }
                }
            }
        }
    }

    pub fn set(&mut self, path: PathBuf, mtime: u64, size: u64, vectors: Vec<Vec<f32>>) {
        // Con vectores vacíos también se guarda: marca la foto como analizada.
        self.entries.insert(
            path,
            EmbeddingEntry {
                mtime,
                size,
                vectors,
            },
        );
    }

}

pub fn load_embeddings(paths: &AppPaths) -> EmbeddingCache {
    storage::read_json::<EmbeddingCache>(&paths.face_embeddings_file())
        .ok()
        .flatten()
        .filter(|cache| cache.version == EMBEDDING_VERSION)
        .unwrap_or_default()
}

pub fn save_embeddings(paths: &AppPaths, cache: &EmbeddingCache) -> io::Result<()> {
    let mut cache = cache.clone();
    cache.version = EMBEDDING_VERSION;
    storage::atomic_write_json(&paths.face_embeddings_file(), &cache)
}

// ---------------------------------------------------------------------------
// Agrupación por similitud
// ---------------------------------------------------------------------------

/// Grupo de caras parecidas (una persona, con nombre o sin él).
#[derive(Clone, Debug, PartialEq)]
pub struct FaceCluster {
    pub key: String,
    pub name: Option<String>,
    pub members: Vec<(PathBuf, usize)>,
    pub cover: Option<FaceCover>,
}

impl FaceCluster {
    pub fn photos(&self) -> usize {
        let mut seen = HashSet::new();
        for (path, _) in &self.members {
            seen.insert(path);
        }
        seen.len()
    }
}

struct ClusterAccumulator {
    name: Option<String>,
    members: Vec<(PathBuf, usize)>,
    centroid: Vec<f32>,
    centroid_len: usize,
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a.sqrt() * norm_b.sqrt())
}

impl ClusterAccumulator {
    fn push(&mut self, path: &Path, index: usize, embedding: Option<&[f32]>) {
        self.members.push((path.to_path_buf(), index));
        if let Some(embedding) = embedding {
            if embedding.len() == self.centroid.len() || self.centroid.is_empty() {
                if self.centroid.is_empty() {
                    self.centroid = embedding.to_vec();
                } else {
                    for (slot, value) in self.centroid.iter_mut().zip(embedding) {
                        *slot += value;
                    }
                }
                self.centroid_len += 1;
            }
        }
    }

    fn centroid(&self) -> Option<Vec<f32>> {
        if self.centroid_len == 0 {
            return None;
        }
        Some(
            self.centroid
                .iter()
                .map(|value| value / self.centroid_len as f32)
                .collect(),
        )
    }
}

/// Agrupa las caras: primero las que tienen nombre (una persona por nombre)
/// y después las anónimas por parecido con el centroide de cada grupo.
pub fn cluster_faces(store: &FaceStore, embeddings: &EmbeddingCache) -> Vec<FaceCluster> {
    let mut accumulators: Vec<ClusterAccumulator> = Vec::new();

    // Paso 1: las caras con nombre definen los grupos con nombre.
    for (path, entry) in &store.faces {
        let vectors = embeddings.fresh_vectors(path, entry);
        for (index, face) in entry.faces.iter().enumerate() {
            let Some(person) = &face.person else { continue };
            let embedding = vectors.and_then(|vectors| vectors.get(index)).map(Vec::as_slice);
            match accumulators
                .iter_mut()
                .find(|cluster| {
                    cluster
                        .name
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case(person))
                }) {
                Some(cluster) => cluster.push(path, index, embedding),
                None => {
                    let mut cluster = ClusterAccumulator {
                        name: Some(person.clone()),
                        members: Vec::new(),
                        centroid: Vec::new(),
                        centroid_len: 0,
                    };
                    cluster.push(path, index, embedding);
                    accumulators.push(cluster);
                }
            }
        }
    }

    // Paso 2: las anónimas se unen al grupo más parecido o crean uno nuevo.
    for (path, entry) in &store.faces {
        let vectors = embeddings.fresh_vectors(path, entry);
        for (index, face) in entry.faces.iter().enumerate() {
            if face.person.is_some() {
                continue;
            }
            let embedding = vectors.and_then(|vectors| vectors.get(index)).map(Vec::as_slice);
            let mut best: Option<(usize, f32)> = None;
            if let Some(embedding) = embedding {
                for (position, cluster) in accumulators.iter().enumerate() {
                    // Un grupo con nombre es autoritativo: las caras anónimas no
                    // se le cuelgan (quedarían contadas pero fuera de su vista).
                    if cluster.name.is_some() {
                        continue;
                    }
                    let Some(centroid) = cluster.centroid() else { continue };
                    let similarity = cosine(&centroid, embedding);
                    if best.is_none_or(|(_, score)| similarity > score) {
                        best = Some((position, similarity));
                    }
                }
            }
            match best {
                Some((position, similarity)) if similarity >= CLUSTER_THRESHOLD => {
                    accumulators[position].push(path, index, embedding);
                }
                _ => {
                    let mut cluster = ClusterAccumulator {
                        name: None,
                        members: Vec::new(),
                        centroid: Vec::new(),
                        centroid_len: 0,
                    };
                    cluster.push(path, index, embedding);
                    accumulators.push(cluster);
                }
            }
        }
    }

    let mut clusters: Vec<FaceCluster> = accumulators
        .into_iter()
        .filter(|cluster| !cluster.members.is_empty())
        .map(|cluster| {
            let mut chosen = cluster.members[0].clone();
            if let Some(name) = &cluster.name {
                if let Some(custom) = store.person_cover(name) {
                    let valid = store
                        .faces
                        .get(&custom.path)
                        .is_some_and(|entry| custom.index < entry.faces.len());
                    if valid {
                        chosen = (custom.path.clone(), custom.index);
                    }
                }
            }
            let (path, index) = chosen;
            let mtime = store
                .faces
                .get(&path)
                .map(|entry| entry.mtime)
                .unwrap_or(0);
            let key = match &cluster.name {
                Some(name) => format!("name:{}", name.to_lowercase()),
                None => format!("u:{}#{}", path.display(), index),
            };
            FaceCluster {
                key,
                name: cluster.name,
                cover: Some(FaceCover {
                    path,
                    index,
                    mtime,
                }),
                members: cluster.members,
            }
        })
        .collect();
    clusters.sort_by(|a, b| match (&a.name, &b.name) {
        (Some(a_name), Some(b_name)) => a_name.to_lowercase().cmp(&b_name.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.members.len().cmp(&a.members.len()),
    });
    clusters
}

// ---------------------------------------------------------------------------
// Persistencia
// ---------------------------------------------------------------------------

pub struct LoadedFaces {
    pub store: FaceStore,
    pub warning: Option<String>,
}

pub fn load_or_init(paths: &AppPaths) -> io::Result<LoadedFaces> {
    let file = paths.faces_file();
    match storage::read_json::<FaceStore>(&file) {
        Ok(Some(store)) => match store.validate() {
            Ok(()) => Ok(LoadedFaces {
                store,
                warning: None,
            }),
            Err(error) => recover_invalid(paths, error.to_string()),
        },
        Ok(None) => {
            let store = FaceStore::default();
            save(paths, &store)?;
            Ok(LoadedFaces {
                store,
                warning: None,
            })
        }
        Err(error) => recover_invalid(paths, error.to_string()),
    }
}

fn recover_invalid(paths: &AppPaths, reason: String) -> io::Result<LoadedFaces> {
    let moved = storage::preserve_invalid_file(&paths.faces_file())?;
    let store = FaceStore::default();
    save(paths, &store)?;
    let warning = match moved {
        Some(backup) => format!(
            "faces.json no era válido ({reason}); se conservó como {} y se creó un almacén vacío",
            backup.display()
        ),
        None => format!("faces.json no era válido ({reason}); se creó un almacén vacío"),
    };
    Ok(LoadedFaces {
        store,
        warning: Some(warning),
    })
}

pub fn save(paths: &AppPaths, store: &FaceStore) -> io::Result<()> {
    store
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    storage::atomic_write_json(&paths.faces_file(), store)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(person: Option<&str>) -> FaceRecord {
        FaceRecord {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
            score: 0.9,
            person: person.map(str::to_string),
        }
    }

    fn unit(angle: f32) -> Vec<f32> {
        vec![angle.cos(), angle.sin()]
    }

    #[test]
    fn normalizes_person_names() {
        assert_eq!(normalize_person("  Ana ").unwrap(), "Ana");
        assert!(normalize_person("   ").is_err());
        assert!(normalize_person(&"x".repeat(MAX_PERSON_CHARS + 1)).is_err());
        assert!(normalize_person("con\ttabulador").is_err());
    }

    #[test]
    fn store_roundtrips_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"));
        paths.ensure().unwrap();
        let mut store = FaceStore::default();
        let photo = PathBuf::from("/fotos/a.jpg");
        store.set_entry(
            photo.clone(),
            FaceEntry {
                mtime: 10,
                size: 20,
                faces: vec![face(Some("Ana")), face(None)],
            },
        );
        save(&paths, &store).unwrap();
        let loaded = load_or_init(&paths).unwrap();
        assert_eq!(loaded.store, store);
        let persons: Vec<_> = loaded
            .store
            .faces
            .values()
            .flat_map(|entry| entry.faces.iter())
            .filter_map(|face| face.person.clone())
            .collect();
        assert_eq!(persons, vec!["Ana".to_string()]);

        let mut invalid = store.clone();
        invalid.faces.get_mut(&photo).unwrap().faces[0].score = 2.0;
        assert!(invalid.validate().is_err());

        let mut invalid = store;
        invalid.version = 99;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn renames_and_clears_people() {
        let mut store = FaceStore::default();
        store.faces.insert(
            PathBuf::from("/a.jpg"),
            FaceEntry {
                mtime: 0,
                size: 0,
                faces: vec![face(Some("Ana")), face(Some("ana"))],
            },
        );
        assert_eq!(store.rename_person("Ana", "Luis").unwrap(), Some(2));
        assert!(store
            .faces
            .values()
            .flat_map(|entry| entry.faces.iter())
            .all(|face| face.person.as_deref() == Some("Luis")));
        assert_eq!(store.clear_person("luis"), 2);
        assert!(store
            .faces
            .values()
            .flat_map(|entry| entry.faces.iter())
            .all(|face| face.person.is_none()));
    }

    #[test]
    fn clusters_similar_embeddings_and_seeds_names() {
        let mut store = FaceStore::default();
        let mut embeddings = EmbeddingCache::default();
        // Dos caras parecidas (ángulo 0 y 0.1) y una distinta (1.4 rad).
        for (index, angle) in [0.0f32, 0.1, 1.4].iter().enumerate() {
            let path = PathBuf::from(format!("/f{index}.jpg"));
            store.faces.insert(
                path.clone(),
                FaceEntry {
                    mtime: 1,
                    size: 1,
                    faces: vec![face(None)],
                },
            );
            embeddings.entries.insert(
                path,
                EmbeddingEntry {
                    mtime: 1,
                    size: 1,
                    vectors: vec![unit(*angle)],
                },
            );
        }
        let clusters = cluster_faces(&store, &embeddings);
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].members.len(), 2);

        // Si se nombra una de las caras, su grupo pasa a llevar el nombre.
        let first = PathBuf::from("/f0.jpg");
        store.faces.get_mut(&first).unwrap().faces[0].person = Some("Ana".to_string());
        let clusters = cluster_faces(&store, &embeddings);
        assert_eq!(clusters[0].name.as_deref(), Some("Ana"));
        assert!(clusters[0].key.starts_with("name:"));
    }

    #[test]
    fn removes_faces_by_index() {
        let mut store = FaceStore::default();
        store.faces.insert(
            PathBuf::from("/a.jpg"),
            FaceEntry {
                mtime: 0,
                size: 0,
                faces: vec![face(None), face(Some("Ana")), face(None)],
            },
        );
        let members = vec![(PathBuf::from("/a.jpg"), 2), (PathBuf::from("/a.jpg"), 1)];
        assert_eq!(store.remove_faces(&members), 2);
        let entry = store.faces.get(Path::new("/a.jpg")).unwrap();
        assert_eq!(entry.faces.len(), 1);
        assert!(entry.faces[0].person.is_none());

        let mut cache = EmbeddingCache::default();
        cache.entries.insert(
            PathBuf::from("/a.jpg"),
            EmbeddingEntry {
                mtime: 0,
                size: 0,
                vectors: vec![vec![1.0], vec![2.0], vec![3.0]],
            },
        );
        cache.remove_faces(&members);
        assert_eq!(cache.entries[Path::new("/a.jpg")].vectors, vec![vec![1.0]]);
    }

    #[test]
    fn covers_follow_renames_and_validation() {
        let mut store = FaceStore::default();
        store.faces.insert(
            PathBuf::from("/a.jpg"),
            FaceEntry {
                mtime: 1,
                size: 2,
                faces: vec![face(Some("Ana"))],
            },
        );
        store
            .set_person_cover("Ana", PathBuf::from("/a.jpg"), 0)
            .unwrap();
        assert_eq!(store.person_cover("ana").unwrap().index, 0);
        assert!(store.validate().is_ok());

        store.rename_person("Ana", "Luis").unwrap();
        assert!(store.person_cover("Ana").is_none());
        assert_eq!(store.person_cover("Luis").unwrap().path, PathBuf::from("/a.jpg"));

        store.clear_person("Luis");
        assert!(store.person_cover("Luis").is_none());

        assert!(store
            .set_person_cover("Ana", PathBuf::from("relativo.jpg"), 0)
            .is_err());
        let mut invalid = FaceStore::default();
        invalid.covers.insert(
            "ana".to_string(),
            FaceCoverRef {
                path: PathBuf::from("relativo.jpg"),
                index: 0,
            },
        );
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn detaching_zeroes_vectors_without_shifting() {
        let mut cache = EmbeddingCache::default();
        cache.entries.insert(
            PathBuf::from("/a.jpg"),
            EmbeddingEntry {
                mtime: 0,
                size: 0,
                vectors: vec![vec![1.0, 0.0], vec![0.0, 1.0]],
            },
        );
        cache.detach_faces(&[(PathBuf::from("/a.jpg"), 0)]);
        let vectors = &cache.entries[Path::new("/a.jpg")].vectors;
        assert_eq!(vectors.len(), 2);
        assert_eq!(vectors[0], vec![0.0, 0.0]);
        assert_eq!(vectors[1], vec![0.0, 1.0]);
    }

    #[test]
    fn assigns_names_to_members() {
        let mut store = FaceStore::default();
        store.faces.insert(
            PathBuf::from("/a.jpg"),
            FaceEntry {
                mtime: 0,
                size: 0,
                faces: vec![face(None), face(None)],
            },
        );
        let members = vec![(PathBuf::from("/a.jpg"), 1)];
        assert_eq!(store.assign("Ana", &members).unwrap(), 1);
        assert_eq!(store.faces.values().next().unwrap().faces[1].person.as_deref(), Some("Ana"));
        assert!(store.faces.values().next().unwrap().faces[0].person.is_none());
    }
}
