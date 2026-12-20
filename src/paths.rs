//! Resolución de rutas persistentes según la especificación XDG.
//!
//! - Configuración y álbumes: `$XDG_CONFIG_HOME/visor_fotos`
//!   (o `~/.config/visor_fotos`).
//! - Caché de miniaturas: `$XDG_CACHE_HOME/visor_fotos`
//!   (o `~/.cache/visor_fotos`).
//!
//! Nunca se escribe estado junto al ejecutable ni dentro del AppImage.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const APP_DIR_NAME: &str = "visor_fotos";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

impl AppPaths {
    /// Resuelve las rutas a partir del entorno real del proceso.
    pub fn resolve() -> io::Result<Self> {
        Self::resolve_with(|key| env::var_os(key))
    }

    /// Resolución inyectable para pruebas.
    fn resolve_with<F>(lookup: F) -> io::Result<Self>
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let xdg_config = absolute_env(&lookup, "XDG_CONFIG_HOME");
        let xdg_cache = absolute_env(&lookup, "XDG_CACHE_HOME");

        let home = if xdg_config.is_none() || xdg_cache.is_none() {
            Some(home_dir(&lookup).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no se pudo determinar el directorio home: define HOME o XDG_CONFIG_HOME/XDG_CACHE_HOME absolutos",
                )
            })?)
        } else {
            None
        };

        let config_base = match (xdg_config, &home) {
            (Some(dir), _) => dir,
            (None, Some(home)) => home.join(".config"),
            (None, None) => unreachable!("el home es obligatorio si falta XDG_CONFIG_HOME"),
        };
        let cache_base = match (xdg_cache, &home) {
            (Some(dir), _) => dir,
            (None, Some(home)) => home.join(".cache"),
            (None, None) => unreachable!("el home es obligatorio si falta XDG_CACHE_HOME"),
        };

        Ok(Self {
            config_dir: config_base.join(APP_DIR_NAME),
            cache_dir: cache_base.join(APP_DIR_NAME),
        })
    }

    /// Crea los directorios de estado y caché si aún no existen.
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(self.thumbs_dir())?;
        Ok(())
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn albums_file(&self) -> PathBuf {
        self.config_dir.join("albums.json")
    }

    pub fn thumbs_dir(&self) -> PathBuf {
        self.cache_dir.join("thumbs")
    }

    /// Índice persistente de metadatos del escáner.
    pub fn metadata_index_file(&self) -> PathBuf {
        self.cache_dir.join("metadata-index.json")
    }

    /// Versiones remuxeadas de vídeos para reproducirlos con compatibilidad.
    pub fn video_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("video")
    }

    /// Favoritos, estrellas y etiquetas por foto.
    pub fn marks_file(&self) -> PathBuf {
        self.config_dir.join("marks.json")
    }

    /// Rostros detectados y personas asignadas por foto.
    pub fn faces_file(&self) -> PathBuf {
        self.config_dir.join("faces.json")
    }

    /// Hashes de las carpetas protegidas con contraseña.
    pub fn locks_file(&self) -> PathBuf {
        self.config_dir.join("locks.json")
    }

    /// Vectores de reconocimiento facial (caché regenerable).
    pub fn face_embeddings_file(&self) -> PathBuf {
        self.cache_dir.join("face-embeddings.json")
    }

    /// Tamaño y estado de la ventana nativa entre ejecuciones.
    pub fn window_state_file(&self) -> PathBuf {
        self.config_dir.join("window.json")
    }

    /// Construye rutas aisladas para pruebas sin tocar el entorno del proceso.
    #[cfg(test)]
    pub(crate) fn for_tests(config_home: &Path, cache_home: &Path) -> Self {
        Self::resolve_with(|key| match key {
            "XDG_CONFIG_HOME" => Some(config_home.as_os_str().to_os_string()),
            "XDG_CACHE_HOME" => Some(cache_home.as_os_str().to_os_string()),
            _ => None,
        })
        .expect("las rutas de prueba deben ser absolutas")
    }
}

fn absolute_env<F>(lookup: &F, key: &str) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString>,
{
    let value = lookup(key)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    // XDG Base Directory Specification: las rutas relativas se ignoran.
    path.is_absolute().then_some(path)
}

fn home_dir<F>(lookup: &F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString>,
{
    let value = lookup("HOME")?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn resolver(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = vars
            .iter()
            .map(|(key, value)| ((*key).to_string(), OsString::from(value)))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn uses_xdg_variables_when_absolute() {
        let paths = AppPaths::resolve_with(resolver(&[
            ("HOME", "/home/persona"),
            ("XDG_CONFIG_HOME", "/datos/config"),
            ("XDG_CACHE_HOME", "/datos/cache"),
        ]))
        .unwrap();

        assert_eq!(
            paths.config_file(),
            PathBuf::from("/datos/config/visor_fotos/config.json")
        );
        assert_eq!(
            paths.albums_file(),
            PathBuf::from("/datos/config/visor_fotos/albums.json")
        );
        assert_eq!(
            paths.thumbs_dir(),
            PathBuf::from("/datos/cache/visor_fotos/thumbs")
        );
        assert_eq!(
            paths.metadata_index_file(),
            PathBuf::from("/datos/cache/visor_fotos/metadata-index.json")
        );
        assert_eq!(
            paths.window_state_file(),
            PathBuf::from("/datos/config/visor_fotos/window.json")
        );
        assert_eq!(
            paths.marks_file(),
            PathBuf::from("/datos/config/visor_fotos/marks.json")
        );
        assert_eq!(
            paths.video_cache_dir(),
            PathBuf::from("/datos/cache/visor_fotos/video")
        );
        assert_eq!(
            paths.faces_file(),
            PathBuf::from("/datos/config/visor_fotos/faces.json")
        );
        assert_eq!(
            paths.face_embeddings_file(),
            PathBuf::from("/datos/cache/visor_fotos/face-embeddings.json")
        );
        assert_eq!(
            paths.locks_file(),
            PathBuf::from("/datos/config/visor_fotos/locks.json")
        );
    }

    #[test]
    fn falls_back_to_home_when_variables_are_missing() {
        let paths = AppPaths::resolve_with(resolver(&[("HOME", "/home/persona")])).unwrap();

        assert_eq!(
            paths.config_file(),
            PathBuf::from("/home/persona/.config/visor_fotos/config.json")
        );
        assert_eq!(
            paths.thumbs_dir(),
            PathBuf::from("/home/persona/.cache/visor_fotos/thumbs")
        );
    }

    #[test]
    fn ignores_empty_or_relative_xdg_variables() {
        let paths = AppPaths::resolve_with(resolver(&[
            ("HOME", "/home/persona"),
            ("XDG_CONFIG_HOME", "relativo/config"),
            ("XDG_CACHE_HOME", ""),
        ]))
        .unwrap();

        assert_eq!(
            paths.config_file(),
            PathBuf::from("/home/persona/.config/visor_fotos/config.json")
        );
        assert_eq!(
            paths.cache_dir(),
            Path::new("/home/persona/.cache/visor_fotos")
        );
    }

    #[test]
    fn works_without_home_if_both_xdg_paths_exist() {
        let paths = AppPaths::resolve_with(resolver(&[
            ("XDG_CONFIG_HOME", "/tmp/cfg"),
            ("XDG_CACHE_HOME", "/tmp/cache"),
        ]))
        .unwrap();

        assert_eq!(paths.config_dir(), Path::new("/tmp/cfg/visor_fotos"));
        assert_eq!(paths.cache_dir(), Path::new("/tmp/cache/visor_fotos"));
    }

    #[test]
    fn fails_without_any_base_directory() {
        let result = AppPaths::resolve_with(resolver(&[]));
        assert!(result.is_err());
    }

    #[test]
    fn ensure_creates_state_and_cache_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let cache = dir.path().join("cache");
        let paths = AppPaths::resolve_with(resolver(&[
            ("XDG_CONFIG_HOME", config.to_str().unwrap()),
            ("XDG_CACHE_HOME", cache.to_str().unwrap()),
        ]))
        .unwrap();

        paths.ensure().unwrap();
        assert!(paths.config_dir().is_dir());
        assert!(paths.thumbs_dir().is_dir());
    }
}
