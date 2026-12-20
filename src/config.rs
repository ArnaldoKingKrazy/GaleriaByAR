//! Configuración persistente (`config.json`) y vista predeterminada.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use crate::paths::AppPaths;
use crate::storage;

pub const CONFIG_VERSION: u32 = 1;

/// Vista que se muestra al abrir la aplicación.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DefaultView {
    /// Todas las carpetas registradas.
    #[default]
    All,
    /// Una carpeta registrada concreta (se muestra de forma recursiva).
    Folder { path: PathBuf },
    /// Un álbum virtual concreto.
    Album { album_id: String },
}

// Deserialización estricta: serde no aplica `deny_unknown_fields` a las
// variantes internamente etiquetadas, así que validamos la forma exacta a mano.
impl<'de> Deserialize<'de> for DefaultView {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            kind: String,
            #[serde(default)]
            path: Option<PathBuf>,
            #[serde(default)]
            album_id: Option<String>,
        }

        let raw = Raw::deserialize(deserializer)?;
        match raw.kind.as_str() {
            "all" => {
                if raw.path.is_some() || raw.album_id.is_some() {
                    return Err(de::Error::custom(
                        "la vista «all» no admite path ni album_id",
                    ));
                }
                Ok(Self::All)
            }
            "folder" => {
                if raw.album_id.is_some() {
                    return Err(de::Error::custom("la vista «folder» no admite album_id"));
                }
                let path = raw.path.ok_or_else(|| de::Error::missing_field("path"))?;
                Ok(Self::Folder { path })
            }
            "album" => {
                if raw.path.is_some() {
                    return Err(de::Error::custom("la vista «album» no admite path"));
                }
                let album_id = raw
                    .album_id
                    .ok_or_else(|| de::Error::missing_field("album_id"))?;
                Ok(Self::Album { album_id })
            }
            other => Err(de::Error::unknown_variant(
                other,
                &["all", "folder", "album"],
            )),
        }
    }
}

/// Tipo de presentación de la galería.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    /// Cuadrícula justificada según la relación de aspecto (estilo Google Photos).
    #[default]
    Justified,
    /// Cuadrícula uniforme de miniaturas cuadradas.
    Grid,
    /// Lista vertical con miniatura, nombre y datos de la foto.
    List,
}

/// Orden de la galería.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// Más recientes primero (por defecto).
    #[default]
    DateDesc,
    DateAsc,
    NameAsc,
    NameDesc,
    SizeDesc,
}

/// Tema visual de la interfaz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    /// Sigue la preferencia del sistema.
    Auto,
}

/// Calidad de la edición de vídeo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQuality {
    /// Rápida: ideal para pruebas o equipos lentos.
    Fast,
    #[default]
    Balanced,
    /// Más lenta, mejor resultado visual.
    High,
}

/// Preferencias ajustables desde la interfaz.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    /// Altura de las miniaturas de la cuadrícula (64–640).
    pub thumb_height: u32,
    pub sort_order: SortOrder,
    /// Guarda una copia del original antes de sobrescribirlo al editar.
    pub backup_on_edit: bool,
    /// Días sin usar tras los que se borra una miniatura de la caché.
    pub cache_max_age_days: u64,
    /// Tamaño máximo de la caché de miniaturas en bytes.
    pub cache_max_bytes: u64,
    /// Días sin ver una ruta tras los que se descarta del índice de metadatos.
    pub index_ttl_days: u64,
    pub theme: Theme,
    /// Color de acento en formato `#rrggbb`.
    pub accent: String,
    /// Segundos entre fotos durante la presentación automática.
    pub slideshow_seconds: u32,
    /// Patrones de archivos o carpetas que no se escanean.
    pub exclude_patterns: Vec<String>,
    /// Reduce la altura de la cabecera y la barra superior.
    pub compact_header: bool,
    /// Muestra las rutas de las carpetas en tarjetas y cabecera.
    pub show_folder_paths: bool,
    /// Reduce la densidad de la barra lateral.
    pub compact_sidebar: bool,
    /// Refresca las vistas cuando cambian las carpetas vigiladas.
    pub auto_refresh: bool,
    /// Calidad JPEG al guardar fotos editadas (50–100).
    pub jpeg_quality: u8,
    pub video_quality: VideoQuality,
    /// Incluye archivos y subcarpetas ocultas (empiezan por punto) al escanear.
    pub include_hidden: bool,
    /// Minutos de inactividad antes de bloquear las carpetas protegidas.
    pub lock_timeout_minutes: u32,
    /// Muestra las cajas de rostros sobre las fotos del visor.
    pub show_face_boxes: bool,
}

/// `true` si el color es un `#rrggbb` válido.
pub fn is_accent_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|byte| byte.is_ascii_hexdigit())
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            thumb_height: 320,
            sort_order: SortOrder::DateDesc,
            backup_on_edit: true,
            cache_max_age_days: 60,
            cache_max_bytes: 2 * 1024 * 1024 * 1024,
            index_ttl_days: 30,
            theme: Theme::Dark,
            accent: "#8fb4ff".to_string(),
            slideshow_seconds: 5,
            exclude_patterns: Vec::new(),
            compact_header: false,
            show_folder_paths: true,
            compact_sidebar: false,
            auto_refresh: true,
            jpeg_quality: 92,
            video_quality: VideoQuality::Balanced,
            include_hidden: false,
            lock_timeout_minutes: 10,
            show_face_boxes: false,
        }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(64..=640).contains(&self.thumb_height) {
            return Err(ConfigError::InvalidPreference(
                "el tamaño de miniatura debe estar entre 64 y 640 píxeles".to_string(),
            ));
        }
        if !(1..=3650).contains(&self.cache_max_age_days) {
            return Err(ConfigError::InvalidPreference(
                "la caducidad de la caché debe estar entre 1 y 3650 días".to_string(),
            ));
        }
        if !(64 * 1024 * 1024..=1024 * 1024 * 1024 * 1024).contains(&self.cache_max_bytes) {
            return Err(ConfigError::InvalidPreference(
                "el límite de caché debe estar entre 64 MB y 1 TB".to_string(),
            ));
        }
        if !(1..=365).contains(&self.index_ttl_days) {
            return Err(ConfigError::InvalidPreference(
                "la caducidad del índice debe estar entre 1 y 365 días".to_string(),
            ));
        }
        if !(2..=60).contains(&self.slideshow_seconds) {
            return Err(ConfigError::InvalidPreference(
                "la presentación automática debe durar entre 2 y 60 segundos".to_string(),
            ));
        }
        if !(1..=120).contains(&self.lock_timeout_minutes) {
            return Err(ConfigError::InvalidPreference(
                "el bloqueo por inactividad debe estar entre 1 y 120 minutos".to_string(),
            ));
        }
        if !(50..=100).contains(&self.jpeg_quality) {
            return Err(ConfigError::InvalidPreference(
                "la calidad JPEG debe estar entre 50 y 100".to_string(),
            ));
        }
        if !is_accent_color(&self.accent) {
            return Err(ConfigError::InvalidPreference(
                "el color de acento debe tener el formato #rrggbb".to_string(),
            ));
        }
        if self.exclude_patterns.len() > 100 {
            return Err(ConfigError::InvalidPreference(
                "como máximo se admiten 100 patrones de exclusión".to_string(),
            ));
        }
        for pattern in &self.exclude_patterns {
            if pattern.trim().is_empty() || pattern.chars().count() > 200 {
                return Err(ConfigError::InvalidPreference(
                    "cada patrón de exclusión debe tener entre 1 y 200 caracteres".to_string(),
                ));
            }
            if pattern.chars().any(char::is_control) {
                return Err(ConfigError::InvalidPreference(
                    "los patrones de exclusión no admiten caracteres de control".to_string(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub default_view: DefaultView,
    /// Tipo de presentación de la galería elegido por el usuario.
    #[serde(default)]
    pub view_mode: ViewMode,
    /// Carpetas raíz registradas para escanear.
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    /// Preferencias de la interfaz y del rendimiento.
    #[serde(default)]
    pub preferences: Preferences,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            default_view: DefaultView::All,
            view_mode: ViewMode::Justified,
            folders: Vec::new(),
            preferences: Preferences::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    UnsupportedVersion(u32),
    FolderNotAbsolute(PathBuf),
    FolderNotRegistered(PathBuf),
    InvalidAlbumId,
    InvalidView(String),
    InvalidPreference(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "versión de configuración no soportada: {version}")
            }
            Self::FolderNotAbsolute(path) => {
                write!(
                    f,
                    "la carpeta debe ser una ruta absoluta y limpia: {}",
                    path.display()
                )
            }
            Self::FolderNotRegistered(path) => {
                write!(f, "la carpeta no está registrada: {}", path.display())
            }
            Self::InvalidAlbumId => write!(f, "el identificador de álbum no puede estar vacío"),
            Self::InvalidView(reason) => write!(f, "vista predeterminada inválida: {reason}"),
            Self::InvalidPreference(reason) => write!(f, "preferencia inválida: {reason}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Comprueba que una ruta sea absoluta y no contenga `.` ni `..`.
///
/// No se canonicaliza aquí: las rutas de álbumes deben conservarse exactamente
/// como se guardaron, sin resolver enlaces simbólicos ni reinterpretarlas.
pub fn is_clean_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().is_empty()
        && !path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
}

impl DefaultView {
    pub fn validate(&self) -> Result<(), ConfigError> {
        match self {
            Self::All => Ok(()),
            Self::Folder { path } => {
                if is_clean_absolute(path) {
                    Ok(())
                } else {
                    Err(ConfigError::FolderNotAbsolute(path.clone()))
                }
            }
            Self::Album { album_id } => {
                if album_id.trim().is_empty() {
                    Err(ConfigError::InvalidAlbumId)
                } else {
                    Ok(())
                }
            }
        }
    }
}

impl AppConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion(self.version));
        }
        self.default_view.validate()?;
        self.preferences.validate()?;
        if let DefaultView::Folder { path } = &self.default_view {
            if !self.covers_folder(path) {
                return Err(ConfigError::FolderNotRegistered(path.clone()));
            }
        }
        for (index, folder) in self.folders.iter().enumerate() {
            if !is_clean_absolute(folder) {
                return Err(ConfigError::FolderNotAbsolute(folder.clone()));
            }
            if self.folders[..index].contains(folder) {
                return Err(ConfigError::InvalidView(format!(
                    "carpeta duplicada: {}",
                    folder.display()
                )));
            }
        }
        Ok(())
    }

    /// `true` si la ruta es una carpeta registrada o una subcarpeta suya.
    pub fn covers_folder(&self, path: &Path) -> bool {
        self.folders
            .iter()
            .any(|folder| path == folder || path.starts_with(folder))
    }

    /// Registra una carpeta ya normalizada. Devuelve `true` si era nueva.
    pub fn add_folder(&mut self, folder: PathBuf) -> Result<bool, ConfigError> {
        if !is_clean_absolute(&folder) {
            return Err(ConfigError::FolderNotAbsolute(folder));
        }
        if self.folders.contains(&folder) {
            return Ok(false);
        }
        self.folders.push(folder);
        Ok(true)
    }

    /// Deja de escanear una carpeta. No toca ningún archivo del disco.
    ///
    /// Si la vista predeterminada apuntaba a esa carpeta, vuelve a `all`.
    pub fn remove_folder(&mut self, folder: &Path) -> bool {
        let before = self.folders.len();
        self.folders.retain(|registered| registered != folder);
        let removed = self.folders.len() != before;
        if removed {
            if let DefaultView::Folder { path } = &self.default_view {
                if path == folder || path.starts_with(folder) {
                    self.default_view = DefaultView::All;
                }
            }
        }
        removed
    }

    /// Fija la vista predeterminada tras validar sus referencias locales.
    ///
    /// La existencia del álbum referenciado se comprueba en la capa API, que
    /// conoce el almacén de álbumes.
    pub fn set_default_view(&mut self, view: DefaultView) -> Result<(), ConfigError> {
        view.validate()?;
        match &view {
            DefaultView::All => {}
            DefaultView::Folder { path } => {
                if !self.covers_folder(path) {
                    return Err(ConfigError::FolderNotRegistered(path.clone()));
                }
            }
            DefaultView::Album { .. } => {}
        }
        self.default_view = view;
        Ok(())
    }

    /// Cambia el tipo de presentación de la galería.
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        self.view_mode = mode;
    }
}

pub struct LoadedConfig {
    pub config: AppConfig,
    pub warning: Option<String>,
}

/// Carga `config.json` o lo inicializa. Si el archivo está corrupto o no es
/// válido, se conserva con otro nombre y se empieza con la configuración por
/// defecto, sin borrar el contenido original.
pub fn load_or_init(paths: &AppPaths) -> io::Result<LoadedConfig> {
    let file = paths.config_file();
    match storage::read_json::<AppConfig>(&file) {
        Ok(Some(config)) => match config.validate() {
            Ok(()) => Ok(LoadedConfig {
                config,
                warning: None,
            }),
            Err(error) => recover_invalid(paths, error.to_string()),
        },
        Ok(None) => {
            let config = AppConfig::default();
            save(paths, &config)?;
            Ok(LoadedConfig {
                config,
                warning: None,
            })
        }
        Err(error) => recover_invalid(paths, error.to_string()),
    }
}

fn recover_invalid(paths: &AppPaths, reason: String) -> io::Result<LoadedConfig> {
    let moved = storage::preserve_invalid_file(&paths.config_file())?;
    let config = AppConfig::default();
    save(paths, &config)?;
    let warning = match moved {
        Some(backup) => format!(
            "config.json no era válido ({reason}); se conservó como {} y se creó una configuración nueva",
            backup.display()
        ),
        None => format!("config.json no era válido ({reason}); se creó una configuración nueva"),
    };
    Ok(LoadedConfig {
        config,
        warning: Some(warning),
    })
}

pub fn save(paths: &AppPaths, config: &AppConfig) -> io::Result<()> {
    config
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    storage::atomic_write_json(&paths.config_file(), config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(dir: &tempfile::TempDir) -> AppPaths {
        AppPaths::for_tests(&dir.path().join("cfg"), &dir.path().join("cache"))
    }

    #[test]
    fn default_view_serializes_as_internally_tagged_json() {
        let all = serde_json::to_value(DefaultView::All).unwrap();
        assert_eq!(all, serde_json::json!({ "kind": "all" }));

        let folder = DefaultView::Folder {
            path: PathBuf::from("/fotos/viaje"),
        };
        assert_eq!(
            serde_json::to_value(&folder).unwrap(),
            serde_json::json!({ "kind": "folder", "path": "/fotos/viaje" })
        );

        let album = DefaultView::Album {
            album_id: "abc".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&album).unwrap(),
            serde_json::json!({ "kind": "album", "album_id": "abc" })
        );
        assert_eq!(
            serde_json::from_value::<DefaultView>(
                serde_json::json!({ "kind": "album", "album_id": "abc" })
            )
            .unwrap(),
            album
        );
    }

    #[test]
    fn rejects_unknown_view_kind_and_extra_fields() {
        assert!(serde_json::from_str::<DefaultView>(r#"{"kind":"other"}"#).is_err());
        assert!(serde_json::from_str::<DefaultView>(r#"{"kind":"all","path":"/x"}"#).is_err());
    }

    #[test]
    fn defaults_are_valid_and_use_version_one() {
        let config = AppConfig::default();
        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.default_view, DefaultView::All);
        assert_eq!(config.view_mode, ViewMode::Justified);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn view_mode_roundtrips_and_defaults_for_old_configs() {
        let mut config = AppConfig::default();
        config.set_view_mode(ViewMode::List);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""view_mode":"list""#));
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.view_mode, ViewMode::List);

        let old: AppConfig =
            serde_json::from_str(r#"{"version":1,"default_view":{"kind":"all"},"folders":[]}"#)
                .unwrap();
        assert_eq!(old.view_mode, ViewMode::Justified);
        assert!(serde_json::from_str::<AppConfig>(r#"{"view_mode":"otro"}"#).is_err());
    }

    #[test]
    fn preferences_roundtrip_and_default_for_old_configs() {
        let mut config = AppConfig::default();
        assert_eq!(config.preferences, Preferences::default());
        config.preferences.thumb_height = 480;
        config.preferences.sort_order = SortOrder::NameAsc;
        config.preferences.backup_on_edit = false;
        let json = serde_json::to_string(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.preferences, config.preferences);

        let old: AppConfig =
            serde_json::from_str(r#"{"version":1,"default_view":{"kind":"all"},"folders":[]}"#)
                .unwrap();
        assert_eq!(old.preferences, Preferences::default());

        let invalid = Preferences {
            thumb_height: 10,
            ..Default::default()
        };
        assert!(invalid.validate().is_err());
        let invalid = Preferences {
            cache_max_bytes: 1,
            ..Default::default()
        };
        assert!(invalid.validate().is_err());
        let invalid = Preferences {
            accent: "azul".to_string(),
            ..Default::default()
        };
        assert!(invalid.validate().is_err());
        let invalid = Preferences {
            exclude_patterns: vec!["  ".to_string()],
            ..Default::default()
        };
        assert!(invalid.validate().is_err());
        let valid = Preferences {
            theme: Theme::Light,
            accent: "#ff8800".to_string(),
            exclude_patterns: vec!["*.tmp".to_string(), "node_modules".to_string()],
            slideshow_seconds: 8,
            jpeg_quality: 80,
            video_quality: VideoQuality::High,
            ..Default::default()
        };
        assert!(valid.validate().is_ok());
        assert!(serde_json::from_str::<Preferences>(r#"{"desconocida":1}"#).is_err());
    }

    #[test]
    fn folder_view_must_be_registered_and_clean() {
        let mut config = AppConfig::default();
        let folder = PathBuf::from("/fotos");
        assert!(config
            .set_default_view(DefaultView::Folder {
                path: folder.clone()
            })
            .is_err());
        config.add_folder(folder.clone()).unwrap();
        config
            .set_default_view(DefaultView::Folder {
                path: folder.clone(),
            })
            .unwrap();
        assert_eq!(
            config.default_view,
            DefaultView::Folder {
                path: folder.clone()
            }
        );

        let dirty = PathBuf::from("/fotos/../secretos");
        assert!(config.add_folder(dirty).is_err());
        assert!(config
            .set_default_view(DefaultView::Folder {
                path: PathBuf::from("relativa")
            })
            .is_err());
    }

    #[test]
    fn removing_folder_resets_matching_default_view() {
        let mut config = AppConfig::default();
        config.add_folder(PathBuf::from("/fotos")).unwrap();
        config.add_folder(PathBuf::from("/otras")).unwrap();
        config
            .set_default_view(DefaultView::Folder {
                path: PathBuf::from("/fotos"),
            })
            .unwrap();

        assert!(config.remove_folder(Path::new("/otras")));
        assert!(matches!(config.default_view, DefaultView::Folder { .. }));
        assert!(config.remove_folder(Path::new("/fotos")));
        assert_eq!(config.default_view, DefaultView::All);
        assert!(!config.remove_folder(Path::new("/fotos")));
    }

    #[test]
    fn load_initializes_missing_file_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);

        let loaded = load_or_init(&paths).unwrap();
        assert!(loaded.warning.is_none());
        assert!(paths.config_file().exists());

        let mut config = loaded.config;
        config.add_folder(PathBuf::from("/fotos")).unwrap();
        config
            .set_default_view(DefaultView::Album {
                album_id: "album-1".to_string(),
            })
            .unwrap();
        save(&paths, &config).unwrap();

        let reloaded = load_or_init(&paths).unwrap();
        assert!(reloaded.warning.is_none());
        assert_eq!(reloaded.config, config);
    }

    #[test]
    fn corrupt_config_is_preserved_and_replaced_by_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        paths.ensure().unwrap();
        std::fs::write(paths.config_file(), b"{ esto no es json").unwrap();

        let loaded = load_or_init(&paths).unwrap();
        assert!(loaded.warning.is_some());
        assert_eq!(loaded.config, AppConfig::default());
        assert_eq!(
            serde_json::from_slice::<AppConfig>(&std::fs::read(paths.config_file()).unwrap())
                .unwrap(),
            AppConfig::default()
        );
        let preserved: Vec<_> = std::fs::read_dir(paths.config_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".invalido-"))
            .collect();
        assert_eq!(preserved.len(), 1);
        assert_eq!(
            std::fs::read(preserved[0].path()).unwrap(),
            b"{ esto no es json"
        );
    }

    #[test]
    fn semantically_invalid_config_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        paths.ensure().unwrap();
        std::fs::write(
            paths.config_file(),
            r#"{"version":1,"default_view":{"kind":"folder","path":"relativa"},"folders":[]}"#,
        )
        .unwrap();

        let loaded = load_or_init(&paths).unwrap();
        assert!(loaded.warning.is_some());
        assert_eq!(loaded.config.default_view, DefaultView::All);
    }
}
