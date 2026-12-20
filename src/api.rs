//! API REST local (Axum) consumida por el frontend.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::UNIX_EPOCH;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Local;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock, Semaphore};
use tokio_util::io::ReaderStream;
use walkdir::WalkDir;

use crate::albums::{self, AlbumStore, MissingReason, PhotoRef, UnavailableItem};
use crate::backup::{self, BackupError};
use crate::config::{self, is_clean_absolute, AppConfig, DefaultView, ViewMode};
use crate::locks::{self, LockRuntime, LockStore};
use crate::face_detect::FaceEngine;
use crate::faces::{self, EmbeddingCache, FaceEntry, FaceRecord, FaceStore};
use crate::marks::{self, MarkStore};
use crate::media;
use crate::orientation;
use crate::paths::AppPaths;
use crate::photo_edit;
use crate::scanner::{self, Photo, ScanEvent, ScanOutcome, Scanner};
use crate::storage;
use crate::thumbs::{ThumbError, ThumbService, DEFAULT_THUMB_HEIGHT, MAX_PREVIEW_DIMENSION};
use crate::video_edit::{self, JobError};
use crate::watcher;

const MAX_BACKUP_BYTES: u64 = 64 * 1024 * 1024;
/// Tope de la caché de vídeos preparados para reproducir.
const VIDEO_CACHE_LIMIT_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const MAX_ITEMS_PER_REQUEST: usize = 20_000;

#[derive(Clone)]
pub struct AppState {
    pub paths: AppPaths,
    pub config: Arc<RwLock<AppConfig>>,
    pub albums: Arc<RwLock<AlbumStore>>,
    pub marks: Arc<RwLock<MarkStore>>,
    pub scanner: Arc<Scanner>,
    pub thumbs: Arc<ThumbService>,
    pub startup_warnings: Arc<Vec<String>>,
    pub watcher: Option<Arc<watcher::FolderWatcher>>,
    pub faces: Arc<RwLock<FaceStore>>,
    pub locks: Arc<RwLock<LockStore>>,
    lock_runtime: Arc<StdMutex<LockRuntime>>,
    pub face_engine: Arc<StdMutex<Option<FaceEngine>>>,
    pub models_dir: PathBuf,
    face_cancel: Arc<AtomicBool>,
    face_running: Arc<AtomicBool>,
    thumb_slots: Arc<Semaphore>,
    view_tokens: Arc<StdMutex<HashMap<u64, u64>>>,
    dialog_lock: Arc<Mutex<()>>,
    file_edit_lock: Arc<Mutex<()>>,
}

impl AppState {
    // El estado reúne los almacenes de la app: se construye una sola vez.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        config: AppConfig,
        albums: AlbumStore,
        marks: MarkStore,
        faces: FaceStore,
        locks: LockStore,
        models_dir: PathBuf,
        mut startup_warnings: Vec<String>,
    ) -> Self {
        let thumbs = ThumbService::new(paths.thumbs_dir());
        let thumb_workers = std::thread::available_parallelism()
            .map(|cores| cores.get().saturating_sub(1).clamp(2, 4))
            .unwrap_or(2);
        let metadata_index = paths.metadata_index_file();
        let index_ttl_days = config.preferences.index_ttl_days;
        let scanner = Scanner::with_index_ttl(metadata_index, index_ttl_days);
        scanner.set_exclusions(config.preferences.exclude_patterns.clone());
        scanner.set_include_hidden(config.preferences.include_hidden);
        let watched_roots: Vec<PathBuf> = config
            .folders
            .iter()
            .filter(|folder| !locks.protects(folder))
            .cloned()
            .collect();
        let watcher = match watcher::FolderWatcher::with_hidden(
            &watched_roots,
            config.preferences.include_hidden,
        ) {
            Ok(watcher) => Some(Arc::new(watcher)),
            Err(error) => {
                startup_warnings.push(format!(
                    "La actualización automática de carpetas no está disponible: {error}"
                ));
                None
            }
        };
        Self {
            paths,
            config: Arc::new(RwLock::new(config)),
            albums: Arc::new(RwLock::new(albums)),
            marks: Arc::new(RwLock::new(marks)),
            scanner: Arc::new(scanner),
            thumbs: Arc::new(thumbs),
            startup_warnings: Arc::new(startup_warnings),
            watcher,
            faces: Arc::new(RwLock::new(faces)),
            locks: Arc::new(RwLock::new(locks)),
            lock_runtime: Arc::new(StdMutex::new(LockRuntime::new())),
            face_engine: Arc::new(StdMutex::new(None)),
            models_dir,
            face_cancel: Arc::new(AtomicBool::new(false)),
            face_running: Arc::new(AtomicBool::new(false)),
            // Se generan varias miniaturas a la vez (según los núcleos, entre
            // 2 y 4) para que la primera carga no se sienta lenta; el trabajo
            // pesado corre fuera del hilo del runtime.
            thumb_slots: Arc::new(Semaphore::new(thumb_workers)),
            view_tokens: Arc::new(StdMutex::new(HashMap::new())),
            dialog_lock: Arc::new(Mutex::new(())),
            file_edit_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Carpetas bloqueadas ahora mismo (protegidas y sin desbloquear).
    ///
    /// Con `touch` renueva la actividad de la sesión desbloqueada, salvo que
    /// la consulta venga del sondeo de estado del candado.
    async fn hidden_roots(&self, touch: bool) -> Vec<PathBuf> {
        let timeout = {
            let config = self.config.read().await;
            std::time::Duration::from_secs(u64::from(config.preferences.lock_timeout_minutes) * 60)
        };
        let locks = self.locks.read().await;
        let mut runtime = self
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        runtime.expire(timeout);
        if touch && !runtime.is_empty() {
            runtime.touch();
        }
        locks
            .folders
            .keys()
            .filter(|folder| !runtime.is_unlocked(folder))
            .cloned()
            .collect()
    }

    /// Carpetas registradas visibles (fuera de las bloqueadas).
    async fn visible_roots(&self) -> Vec<PathBuf> {
        let folders = {
            let config = self.config.read().await;
            config.folders.clone()
        };
        let hidden = self.hidden_roots(true).await;
        folders
            .into_iter()
            .filter(|folder| !hidden.iter().any(|hidden| folder.starts_with(hidden)))
            .collect()
    }

    /// Raíces que deben vigilarse: registradas y no bloqueadas (o
    /// desbloqueadas). No lee la configuración, así que puede usarse con el
    /// guard de escritura de `config` tomado.
    async fn roots_without_locked(&self, folders: &[PathBuf]) -> Vec<PathBuf> {
        let locks = self.locks.read().await;
        let runtime = self
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        folders
            .iter()
            .filter(|folder| !locks.protects(folder) || runtime.is_unlocked(folder))
            .cloned()
            .collect()
    }

    async fn path_hidden(&self, path: &Path) -> bool {
        let hidden = self.hidden_roots(true).await;
        hidden
            .iter()
            .any(|folder| path == folder || path.starts_with(folder))
    }

    async fn snapshot(&self) -> (AppConfig, AlbumStore) {
        // Orden de bloqueo global: configuración y luego álbumes.
        let config = self.config.read().await;
        let albums = self.albums.read().await;
        (config.clone(), albums.clone())
    }
}

fn parse_view_token(raw: &str) -> Option<(u64, u64)> {
    let (session, seq) = raw.split_once('-')?;
    Some((session.parse().ok()?, seq.parse().ok()?))
}

/// Registra la vista más reciente de una sesión del frontend.
fn apply_view_token(state: &AppState, raw: Option<&str>) {
    let Some((session, seq)) = raw.and_then(parse_view_token) else {
        return;
    };
    let mut tokens = state
        .view_tokens
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let current = tokens.entry(session).or_insert(0);
    if seq > *current {
        *current = seq;
    }
}

/// Una petición de miniatura es obsoleta si pertenece a una vista anterior
/// de la misma sesión (por ejemplo al cambiar rápido de carpeta).
fn view_token_is_stale(state: &AppState, raw: Option<&str>) -> bool {
    let Some((session, seq)) = raw.and_then(parse_view_token) else {
        return false;
    };
    let tokens = state
        .view_tokens
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    tokens.get(&session).is_some_and(|current| seq < *current)
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

fn internal(context: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("{context}: {error}"))
}

// ---------------------------------------------------------------------------
// Tipos de entrada y salida
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct AppInfo {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct BootstrapResponse {
    app: AppInfo,
    config: AppConfig,
    resolved_default_view: DefaultView,
    default_view_warning: Option<String>,
    albums: Vec<AlbumSummary>,
    marks: BTreeMap<PathBuf, marks::Mark>,
    known_tags: Vec<String>,
    warnings: Vec<String>,
    capabilities: Capabilities,
}

/// Funciones disponibles según las herramientas encontradas.
#[derive(Serialize)]
struct Capabilities {
    photo_edit: bool,
    video_edit: bool,
    ffmpeg: bool,
}

#[derive(Serialize)]
struct ConfigResponse {
    config: AppConfig,
    resolved_default_view: DefaultView,
    default_view_warning: Option<String>,
}

#[derive(Serialize)]
struct FolderInfo {
    path: PathBuf,
    exists: bool,
}

#[derive(Serialize)]
struct FoldersResponse {
    folders: Vec<FolderInfo>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderRequest {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewModeRequest {
    view_mode: ViewMode,
}

#[derive(Serialize)]
struct FolderAddResponse {
    added: bool,
    folder: PathBuf,
    config: AppConfig,
    resolved_default_view: DefaultView,
    default_view_warning: Option<String>,
}

#[derive(Serialize)]
struct FolderPickResponse {
    cancelled: bool,
    added: Option<bool>,
    folder: Option<PathBuf>,
    config: Option<AppConfig>,
    resolved_default_view: Option<DefaultView>,
    default_view_warning: Option<String>,
}

#[derive(Serialize)]
struct FolderRemoveResponse {
    removed: bool,
    config: AppConfig,
    resolved_default_view: DefaultView,
    default_view_warning: Option<String>,
}

#[derive(Deserialize)]
struct PhotosQuery {
    folder: Option<String>,
    vt: Option<String>,
    stream: Option<u8>,
}

#[derive(Deserialize)]
struct ViewTokenQuery {
    vt: Option<String>,
}

#[derive(Serialize)]
struct PhotosResponse {
    photos: Vec<Photo>,
    warnings: Vec<String>,
}

#[derive(Deserialize)]
struct PhotoQuery {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateRequest {
    path: String,
    direction: String,
}

#[derive(Serialize)]
struct RotateResponse {
    orientation: u16,
    modified_ms: i64,
    swapped: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhotoEditRequest {
    path: String,
    edit: photo_edit::PhotoEdit,
}

#[derive(Serialize)]
struct PhotoEditResponse {
    modified_ms: i64,
    width: u32,
    height: u32,
    taken_at: i64,
    size_bytes: u64,
    /// La edición deja la imagen ya orientada.
    orientation: u16,
    backup: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoPrepareRequest {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoEditRequest {
    path: String,
    edit: video_edit::VideoEdit,
}

#[derive(Serialize)]
struct VideoEditResult {
    modified_ms: i64,
    width: u32,
    height: u32,
    duration_ms: Option<i64>,
    size_bytes: u64,
    backup: Option<PathBuf>,
}

#[derive(Deserialize)]
struct TreeQuery {
    folder: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderCoversRequest {
    folders: Vec<PathBuf>,
}

#[derive(Serialize)]
struct FolderCoversResponse {
    covers: HashMap<PathBuf, Option<scanner::FolderCover>>,
}

#[derive(Serialize)]
struct TreeResponse {
    folders: Vec<scanner::FolderNode>,
}

#[derive(Deserialize)]
struct ThumbQuery {
    path: String,
    h: Option<u32>,
    vt: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
struct AlbumPreview {
    path: PathBuf,
    modified_ms: i64,
}

#[derive(Serialize, Clone, Debug)]
struct AlbumSummary {
    id: String,
    name: String,
    created_at: String,
    updated_at: String,
    item_count: usize,
    available_count: usize,
    missing_count: usize,
    cover_path: Option<PathBuf>,
    /// Portada elegida a mano (si la hay y sigue siendo válida).
    manual_cover: Option<PathBuf>,
    /// Primeros elementos disponibles, para la vista previa tipo mosaico.
    previews: Vec<AlbumPreview>,
}

#[derive(Serialize)]
struct AlbumsResponse {
    albums: Vec<AlbumSummary>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlbumNameRequest {
    name: String,
}

#[derive(Serialize)]
struct AlbumResponse {
    album: AlbumSummary,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlbumCoverRequest {
    /// `null` para volver a la portada automática.
    path: Option<PathBuf>,
}

#[derive(Serialize)]
struct MissingItem {
    path: PathBuf,
    folder: PathBuf,
    added_at: String,
    reason: MissingReason,
    message: &'static str,
}

#[derive(Serialize)]
struct AlbumPhotosResponse {
    album: AlbumSummary,
    photos: Vec<Photo>,
    missing: Vec<MissingItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkRequest {
    path: String,
    mark: marks::Mark,
}

#[derive(Serialize)]
struct MarkResponse {
    path: PathBuf,
    mark: Option<marks::Mark>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemsRequest {
    items: Vec<PhotoRef>,
}

#[derive(Serialize)]
struct AddItemsResponse {
    added: usize,
    duplicates: usize,
    unavailable: Vec<UnavailableItem>,
    album: AlbumSummary,
}

#[derive(Serialize)]
struct RemoveItemsResponse {
    removed: usize,
    album: AlbumSummary,
}

#[derive(Serialize)]
struct TrashItemResult {
    path: PathBuf,
    ok: bool,
    error: Option<String>,
}

#[derive(Serialize)]
struct TrashResponse {
    results: Vec<TrashItemResult>,
    trashed: usize,
    failed: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrashRequest {
    items: Vec<PhotoRef>,
}

#[derive(Serialize)]
struct SaveBackupResponse {
    cancelled: bool,
    path: Option<PathBuf>,
}

#[derive(Serialize)]
struct RestoreResponse {
    cancelled: bool,
    restored: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pre_restore_files: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<AppConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_default_view: Option<DefaultView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_view_warning: Option<String>,
}

// ---------------------------------------------------------------------------
// Utilidades
// ---------------------------------------------------------------------------

struct ResolvedView {
    view: DefaultView,
    warning: Option<String>,
}

/// `true` si la ruta es una carpeta registrada o una subcarpeta suya.
fn folder_covered(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|root| path == root || path.starts_with(root))
}

/// Resuelve la vista predeterminada. Si apunta a una carpeta eliminada o a
/// un álbum inexistente, devuelve `all` con un aviso, sin modificar el
/// archivo silenciosamente.
fn resolve_default_view(config: &AppConfig, albums: &AlbumStore) -> ResolvedView {
    match &config.default_view {
        DefaultView::All => ResolvedView {
            view: DefaultView::All,
            warning: None,
        },
        DefaultView::Folder { path } => {
            if folder_covered(path, &config.folders) {
                ResolvedView {
                    view: DefaultView::Folder { path: path.clone() },
                    warning: None,
                }
            } else {
                ResolvedView {
                    view: DefaultView::All,
                    warning: Some(format!(
                        "La vista predeterminada apuntaba a la carpeta no registrada {}; se muestra «Todas las fotos».",
                        path.display()
                    )),
                }
            }
        }
        DefaultView::Album { album_id } => {
            if albums.contains_album(album_id) {
                ResolvedView {
                    view: DefaultView::Album {
                        album_id: album_id.clone(),
                    },
                    warning: None,
                }
            } else {
                ResolvedView {
                    view: DefaultView::All,
                    warning: Some(
                        "La vista predeterminada apuntaba a un álbum que ya no existe; se muestra «Todas las fotos»."
                            .to_string(),
                    ),
                }
            }
        }
    }
}

fn config_response(config: &AppConfig, albums: &AlbumStore) -> ConfigResponse {
    let resolved = resolve_default_view(config, albums);
    ConfigResponse {
        config: config.clone(),
        resolved_default_view: resolved.view,
        default_view_warning: resolved.warning,
    }
}

fn preview_for_path(path: &Path) -> AlbumPreview {
    let modified_ms = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    AlbumPreview {
        path: path.to_path_buf(),
        modified_ms,
    }
}

fn summarize_album(album: &albums::Album, hidden: &[PathBuf]) -> AlbumSummary {
    let is_hidden = |path: &Path| hidden.iter().any(|folder| path.starts_with(folder));
    let visible: Vec<&albums::AlbumItem> = album
        .items
        .iter()
        .filter(|item| !is_hidden(&item.path))
        .collect();
    let mut available_count = 0usize;
    let mut previews = Vec::new();
    for item in &visible {
        if albums::item_missing_reason(item).is_none() {
            available_count += 1;
            if previews.len() < 4 {
                previews.push(preview_for_path(&item.path));
            }
        }
    }
    let manual_cover = album
        .cover
        .clone()
        .filter(|cover| !is_hidden(cover) && album.items.iter().any(|item| &item.path == cover));
    // La portada manual encabeza el mosaico de la tarjeta del álbum.
    if let Some(cover) = &manual_cover {
        previews.retain(|preview| &preview.path != cover);
        previews.insert(0, preview_for_path(cover));
        previews.truncate(4);
    }
    let cover_path = manual_cover
        .clone()
        .or_else(|| previews.first().map(|preview| preview.path.clone()));
    AlbumSummary {
        id: album.id.clone(),
        name: album.name.clone(),
        created_at: album.created_at.clone(),
        updated_at: album.updated_at.clone(),
        item_count: visible.len(),
        available_count,
        missing_count: visible.len() - available_count,
        cover_path,
        manual_cover,
        previews,
    }
}

async fn summarize_albums(store: AlbumStore, hidden: Vec<PathBuf>) -> Vec<AlbumSummary> {
    tokio::task::spawn_blocking(move || {
        store
            .albums
            .iter()
            .map(|album| summarize_album(album, &hidden))
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn summarize_one(
    store: &AlbumStore,
    album_id: &str,
    hidden: &[PathBuf],
) -> ApiResult<AlbumSummary> {
    store
        .get(album_id)
        .map(|album| summarize_album(album, hidden))
        .ok_or_else(|| ApiError::not_found(format!("El álbum no existe: {album_id}")))
}

/// Convierte la ruta introducida por el usuario en una carpeta canónica.
fn canonicalize_existing_directory(input: &str) -> ApiResult<PathBuf> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("La ruta de la carpeta está vacía"));
    }
    let raw = PathBuf::from(trimmed);
    if !is_clean_absolute(&raw) {
        return Err(ApiError::bad_request(format!(
            "La carpeta debe ser una ruta absoluta sin «..»: {trimmed}"
        )));
    }
    let canonical = fs::canonicalize(&raw).map_err(|error| {
        ApiError::bad_request(format!("No se pudo abrir la carpeta {trimmed}: {error}"))
    })?;
    if !canonical.is_dir() {
        return Err(ApiError::bad_request(format!(
            "La ruta no es una carpeta: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// Parsea una ruta absoluta y limpia recibida por query o JSON.
fn parse_clean_path(input: &str) -> ApiResult<PathBuf> {
    if input.is_empty() {
        return Err(ApiError::bad_request("Falta la ruta"));
    }
    let path = PathBuf::from(input);
    if !is_clean_absolute(&path) {
        return Err(ApiError::bad_request(format!(
            "Ruta no permitida (debe ser absoluta y sin «..»): {input}"
        )));
    }
    Ok(path)
}

fn thumb_error(error: ThumbError) -> ApiError {
    match error {
        ThumbError::NotFound => ApiError::not_found("La foto no existe"),
        ThumbError::InvalidHeight(message) => ApiError::bad_request(message.to_string()),
        ThumbError::Decode(message) | ThumbError::Encode(message) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message)
        }
        ThumbError::Io(message) => {
            ApiError::internal(format!("No se pudo servir la miniatura: {message}"))
        }
    }
}

fn mime_for_path(path: &Path) -> &'static str {
    match scanner::photo_format(path).as_str() {
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" | "ogg" => "video/ogg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "3gp" => "video/3gpp",
        _ => "application/octet-stream",
    }
}

enum ParsedRange {
    Full,
    Partial(u64, u64),
    Unsatisfiable,
}

/// Interpreta la cabecera `Range` para un archivo de `length` bytes.
fn parse_range(header: &str, length: u64) -> ParsedRange {
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return ParsedRange::Full;
    };
    let Some(part) = spec.split(',').next().map(str::trim) else {
        return ParsedRange::Full;
    };
    let Some((start_text, end_text)) = part.split_once('-') else {
        return ParsedRange::Full;
    };
    if length == 0 {
        return ParsedRange::Unsatisfiable;
    }
    if start_text.trim().is_empty() {
        let Ok(suffix) = end_text.trim().parse::<u64>() else {
            return ParsedRange::Full;
        };
        if suffix == 0 {
            return ParsedRange::Unsatisfiable;
        }
        let start = length.saturating_sub(suffix);
        return ParsedRange::Partial(start, length - 1);
    }
    let Ok(start) = start_text.trim().parse::<u64>() else {
        return ParsedRange::Full;
    };
    if start >= length {
        return ParsedRange::Unsatisfiable;
    }
    let end = if end_text.trim().is_empty() {
        length - 1
    } else {
        match end_text.trim().parse::<u64>() {
            Ok(end) => end.min(length - 1),
            Err(_) => return ParsedRange::Full,
        }
    };
    if start > end {
        return ParsedRange::Unsatisfiable;
    }
    ParsedRange::Partial(start, end)
}

/// Sirve un archivo en streaming con soporte de peticiones parciales (`Range`),
/// necesario para reproducir y buscar dentro de un vídeo.
async fn stream_file(
    path: &Path,
    content_type: &'static str,
    cache_control: &'static str,
    range_header: Option<&str>,
) -> ApiResult<Response> {
    let mut file = tokio::fs::File::open(path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ApiError::not_found("El archivo ya no existe")
        } else {
            internal("No se pudo abrir el archivo", error)
        }
    })?;
    let length = file
        .metadata()
        .await
        .map_err(|error| internal("No se pudo leer el tamaño del archivo", error))?
        .len();

    let mut status = StatusCode::OK;
    let mut body_range: Option<(u64, u64)> = None;
    if let Some(range_header) = range_header {
        match parse_range(range_header, length) {
            ParsedRange::Full => {}
            ParsedRange::Partial(start, end) => {
                status = StatusCode::PARTIAL_CONTENT;
                body_range = Some((start, end));
            }
            ParsedRange::Unsatisfiable => {
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                response.headers_mut().insert(
                    CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{length}"))
                        .expect("un rango de bytes siempre es una cabecera válida"),
                );
                return Ok(response);
            }
        }
    }

    let (body, content_length) = if let Some((start, end)) = body_range {
        let chunk = end - start + 1;
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|error| internal("No se pudo posicionar el archivo", error))?;
        (
            Body::from_stream(ReaderStream::with_capacity(file.take(chunk), 64 * 1024)),
            chunk,
        )
    } else {
        (
            Body::from_stream(ReaderStream::with_capacity(file, 64 * 1024)),
            length,
        )
    };

    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&content_length.to_string())
            .expect("un número siempre es una cabecera válida"),
    );
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some((start, end)) = body_range {
        headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{length}"))
                .expect("un rango de bytes siempre es una cabecera válida"),
        );
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(CONTENT_DISPOSITION, HeaderValue::from_static("inline"));
    Ok(response)
}

fn root_contains_file(root: &Path, path: &Path) -> bool {
    if !path.starts_with(root) {
        return false;
    }
    match (fs::canonicalize(root), fs::canonicalize(path)) {
        (Ok(canonical_root), Ok(canonical_path)) => {
            canonical_root.is_dir()
                && canonical_path.is_file()
                && canonical_path.starts_with(&canonical_root)
        }
        _ => false,
    }
}

/// Autorización de lectura/borrado: la foto debe estar dentro de una carpeta
/// registrada o referenciada exactamente por un álbum.
fn is_managed_sync(path: &Path, folder: &Path, roots: &[PathBuf], albums: &AlbumStore) -> bool {
    if !scanner::is_supported_media(path) {
        return false;
    }
    if albums.albums.iter().any(|album| {
        album
            .items
            .iter()
            .any(|item| item.path == path && item.folder == folder)
    }) {
        return true;
    }
    path.parent() == Some(folder) && roots.iter().any(|root| root_contains_file(root, path))
}

/// Comprueba que la ruta sea una foto gestionada y existente.
async fn authorize_existing_photo(state: &AppState, path: &Path) -> ApiResult<()> {
    if !scanner::is_supported_media(path) {
        return Err(ApiError::not_found(
            "El archivo no es una imagen o vídeo soportado",
        ));
    }
    let folder = path
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .to_path_buf();

    if state.path_hidden(path).await {
        return Err(ApiError::not_found("La foto no está disponible"));
    }
    let roots = state.visible_roots().await;
    let in_album = {
        let albums = state.albums.read().await;
        albums.albums.iter().any(|album| {
            album
                .items
                .iter()
                .any(|item| item.path == path && item.folder == folder)
        })
    };
    if in_album && path.is_file() {
        return Ok(());
    }
    if roots.iter().any(|root| root_contains_file(root, path)) {
        return Ok(());
    }
    Err(ApiError::not_found(
        "La foto no pertenece a ninguna carpeta registrada ni álbum",
    ))
}

// ---------------------------------------------------------------------------
// Configuración, carpetas y vista predeterminada
// ---------------------------------------------------------------------------

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "name": "Visor de Fotos",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn bootstrap(State(state): State<AppState>) -> Json<BootstrapResponse> {
    let (config, albums) = state.snapshot().await;
    let (marks, known_tags) = {
        let store = state.marks.read().await;
        (store.marks.clone(), store.known_tags.clone())
    };
    let resolved = resolve_default_view(&config, &albums);
    let hidden = state.hidden_roots(true).await;
    let mut resolved = resolved;
    if let DefaultView::Folder { path } = &resolved.view {
        if hidden.iter().any(|folder| path.starts_with(folder)) {
            resolved = ResolvedView {
                view: DefaultView::All,
                warning: Some(
                    "La vista predeterminada está en una carpeta protegida: se abre Todas las fotos."
                        .to_string(),
                ),
            };
        }
    }
    let summaries = summarize_albums(albums, hidden).await;
    let (ffmpeg, ffprobe) = tokio::task::spawn_blocking(|| {
        (
            media::tool_available("ffmpeg"),
            media::tool_available("ffprobe"),
        )
    })
    .await
    .unwrap_or((false, false));
    Json(BootstrapResponse {
        app: AppInfo {
            name: "Visor de Fotos",
            version: env!("CARGO_PKG_VERSION"),
        },
        config,
        resolved_default_view: resolved.view,
        default_view_warning: resolved.warning,
        albums: summaries,
        marks,
        known_tags,
        warnings: (*state.startup_warnings).clone(),
        capabilities: Capabilities {
            photo_edit: true,
            video_edit: ffmpeg && ffprobe,
            ffmpeg,
        },
    })
}

async fn get_config(State(state): State<AppState>) -> Json<ConfigResponse> {
    let (config, albums) = state.snapshot().await;
    Json(config_response(&config, &albums))
}

/// Cambia las preferencias de la interfaz y del rendimiento.
async fn set_preferences(
    State(state): State<AppState>,
    Json(preferences): Json<config::Preferences>,
) -> ApiResult<Json<ConfigResponse>> {
    preferences
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    // Orden de bloqueo global: configuración y después álbumes.
    let mut config_guard = state.config.write().await;
    let albums = state.albums.read().await;
    let mut next = config_guard.clone();
    next.preferences = preferences;
    config::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar config.json", error))?;
    // Las exclusiones se aplican al siguiente escaneo sin reiniciar.
    state
        .scanner
        .set_exclusions(next.preferences.exclude_patterns.clone());
    state
        .scanner
        .set_include_hidden(next.preferences.include_hidden);
    if let Some(watcher) = &state.watcher {
        watcher.set_include_hidden(next.preferences.include_hidden);
        let roots = state.roots_without_locked(&next.folders).await;
        watcher.sync_roots(&roots);
    }
    *config_guard = next;
    Ok(Json(config_response(&config_guard, &albums)))
}

async fn set_default_view(
    State(state): State<AppState>,
    Json(view): Json<DefaultView>,
) -> ApiResult<Json<ConfigResponse>> {
    // Orden de bloqueo global: configuración y después álbumes.
    let mut config_guard = state.config.write().await;
    let albums = state.albums.read().await;
    let mut next = config_guard.clone();

    next.set_default_view(view.clone())
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if let DefaultView::Album { album_id } = &view {
        if !albums.contains_album(album_id) {
            return Err(ApiError::not_found(format!(
                "El álbum no existe: {album_id}"
            )));
        }
    }

    config::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar config.json", error))?;
    *config_guard = next;
    let response = config_response(&config_guard, &albums);
    Ok(Json(response))
}

async fn set_view_mode(
    State(state): State<AppState>,
    Json(request): Json<ViewModeRequest>,
) -> ApiResult<Json<ConfigResponse>> {
    let mut config_guard = state.config.write().await;
    let albums = state.albums.read().await;
    let mut next = config_guard.clone();
    next.set_view_mode(request.view_mode);

    config::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar config.json", error))?;
    *config_guard = next;
    let response = config_response(&config_guard, &albums);
    Ok(Json(response))
}

async fn list_folders(State(state): State<AppState>) -> Json<FoldersResponse> {
    let folders = state.visible_roots().await;
    let folders = tokio::task::spawn_blocking(move || {
        folders
            .into_iter()
            .map(|path| FolderInfo {
                exists: path.is_dir(),
                path,
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    Json(FoldersResponse { folders })
}

/// Árbol de subcarpetas por cada carpeta registrada (o la carpeta indicada).
///
/// El frontend lo consume para pintar la barra lateral como un explorador.
async fn folder_tree(
    State(state): State<AppState>,
    Query(query): Query<TreeQuery>,
) -> ApiResult<Json<TreeResponse>> {
    let roots = state.visible_roots().await;
    let targets: Vec<PathBuf> = match query.folder {
        Some(folder) => {
            let folder = parse_clean_path(&folder)?;
            if !folder_covered(&folder, &roots) {
                return Err(ApiError::not_found(format!(
                    "La carpeta no pertenece a ninguna carpeta registrada: {}",
                    folder.display()
                )));
            }
            vec![folder]
        }
        None => roots,
    };
    let exclusions = state.scanner.exclusions();
    let include_hidden = state.scanner.include_hidden();
    let folders = tokio::task::spawn_blocking(move || {
        targets
            .into_iter()
            .filter_map(|root| scanner::folder_tree(&root, &exclusions, include_hidden))
            .collect::<Vec<scanner::FolderNode>>()
    })
    .await
    .map_err(|error| internal("El árbol de carpetas falló", error))?;
    Ok(Json(TreeResponse { folders }))
}

async fn register_folder(
    state: &AppState,
    folder: PathBuf,
) -> ApiResult<(bool, AppConfig, AlbumStore)> {
    let albums = state.albums.read().await.clone();
    let mut config_guard = state.config.write().await;
    let mut next = config_guard.clone();
    let added = next
        .add_folder(folder)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if added {
        config::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar config.json", error))?;
        *config_guard = next;
        if let Some(watcher) = &state.watcher {
            let roots = state.roots_without_locked(&config_guard.folders).await;
            watcher.sync_roots(&roots);
        }
    }
    Ok((added, config_guard.clone(), albums))
}

async fn add_folder(
    State(state): State<AppState>,
    Json(request): Json<FolderRequest>,
) -> ApiResult<Json<FolderAddResponse>> {
    let folder = canonicalize_existing_directory(&request.path)?;
    let (added, config, albums) = register_folder(&state, folder.clone()).await?;
    let resolved = resolve_default_view(&config, &albums);
    Ok(Json(FolderAddResponse {
        added,
        folder,
        config,
        resolved_default_view: resolved.view,
        default_view_warning: resolved.warning,
    }))
}

async fn add_folder_pick(State(state): State<AppState>) -> ApiResult<Json<FolderPickResponse>> {
    let _dialog = state.dialog_lock.lock().await;
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Seleccionar carpeta de fotos")
            .pick_folder()
    })
    .await
    .map_err(|error| internal("El diálogo de carpetas falló", error))?;

    let Some(folder) = picked else {
        return Ok(Json(FolderPickResponse {
            cancelled: true,
            added: None,
            folder: None,
            config: None,
            resolved_default_view: None,
            default_view_warning: None,
        }));
    };

    let folder = fs::canonicalize(&folder).map_err(|error| {
        ApiError::bad_request(format!("No se pudo abrir la carpeta elegida: {error}"))
    })?;
    if !folder.is_dir() {
        return Err(ApiError::bad_request("La ruta elegida no es una carpeta"));
    }
    let (added, config, albums) = register_folder(&state, folder.clone()).await?;
    let resolved = resolve_default_view(&config, &albums);
    Ok(Json(FolderPickResponse {
        cancelled: false,
        added: Some(added),
        folder: Some(folder),
        config: Some(config),
        resolved_default_view: Some(resolved.view),
        default_view_warning: resolved.warning,
    }))
}

async fn remove_folder(
    State(state): State<AppState>,
    Json(request): Json<FolderRequest>,
) -> ApiResult<Json<FolderRemoveResponse>> {
    let folder = parse_clean_path(request.path.trim())?;
    let albums = state.albums.read().await.clone();
    let mut config_guard = state.config.write().await;
    let mut next = config_guard.clone();
    let removed = next.remove_folder(&folder);
    if removed {
        config::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar config.json", error))?;
        *config_guard = next;
        if let Some(watcher) = &state.watcher {
            let roots = state.roots_without_locked(&config_guard.folders).await;
            watcher.sync_roots(&roots);
        }
    }
    let resolved = resolve_default_view(&config_guard, &albums);
    Ok(Json(FolderRemoveResponse {
        removed,
        config: config_guard.clone(),
        resolved_default_view: resolved.view,
        default_view_warning: resolved.warning,
    }))
}

// ---------------------------------------------------------------------------
// Fotos y miniaturas
// ---------------------------------------------------------------------------

async fn list_photos(
    State(state): State<AppState>,
    Query(query): Query<PhotosQuery>,
) -> ApiResult<Response> {
    apply_view_token(&state, query.vt.as_deref());
    let folders = state.visible_roots().await;

    let folder = match query.folder {
        Some(folder) => {
            let folder = parse_clean_path(&folder)?;
            if !folder_covered(&folder, &folders) {
                return Err(ApiError::not_found(format!(
                    "La carpeta no pertenece a ninguna carpeta registrada: {}",
                    folder.display()
                )));
            }
            Some(folder)
        }
        None => None,
    };

    if query.stream.unwrap_or(0) != 0 {
        let roots = match folder {
            Some(folder) => vec![folder],
            None => folders,
        };
        return Ok(stream_photos(state, roots));
    }

    let outcome: ScanOutcome = match folder {
        Some(folder) => state.scanner.scan_folder(folder).await,
        None => {
            if folders.is_empty() {
                ScanOutcome::default()
            } else {
                state.scanner.scan_roots(folders).await
            }
        }
    };

    Ok(Json(PhotosResponse {
        photos: outcome.photos,
        warnings: outcome.warnings,
    })
    .into_response())
}

/// Envía las fotos en NDJSON a medida que se inspeccionan. El canal tiene
/// poca capacidad para que el escaneo se detenga solo si el cliente deja de
/// leer (por ejemplo, al cambiar de carpeta o cerrar la ventana).
fn stream_photos(state: AppState, roots: Vec<PathBuf>) -> Response {
    let scanner = Arc::clone(&state.scanner);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(3);

    tokio::task::spawn_blocking(move || {
        let mut emit = |event: ScanEvent| -> bool {
            let payload = match event {
                ScanEvent::Cached(photos) => {
                    serde_json::json!({ "photos": photos, "cached": true })
                }
                ScanEvent::Updated(photos) => {
                    serde_json::json!({ "photos": photos, "updated": true })
                }
                ScanEvent::Removed(paths) => serde_json::json!({ "removed": paths }),
            };
            let line = payload.to_string() + "\n";
            tx.blocking_send(Ok(Bytes::from(line))).is_ok()
        };
        let warnings = scanner.stream_scan_blocking(&roots, 60, &mut emit);
        let done = serde_json::json!({ "done": true, "warnings": warnings }).to_string() + "\n";
        let _ = tx.blocking_send(Ok(Bytes::from(done)));
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn header_range(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

async fn serve_photo(
    State(state): State<AppState>,
    Query(query): Query<PhotoQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let path = parse_clean_path(&query.path)?;
    authorize_existing_photo(&state, &path).await?;
    // TIFF no es renderizable en el WebKitGTK; se sirve una copia convertida
    // a JPEG cuando es posible y el original como último recurso.
    let mut serve_path = path.clone();
    let content_type;
    if matches!(scanner::photo_format(&path).as_str(), "tif" | "tiff") {
        let service = Arc::clone(&state.thumbs);
        let target = tokio::task::spawn_blocking(move || {
            service.ensure_preview_blocking(&path, MAX_PREVIEW_DIMENSION)
        })
        .await
        .map_err(|error| internal("La generación de la vista previa falló", error))?
        .map_err(thumb_error)?;
        serve_path = target;
        content_type = "image/jpeg";
    } else {
        content_type = mime_for_path(&path);
    }
    let range = header_range(&headers);
    stream_file(
        &serve_path,
        content_type,
        "private, max-age=0, must-revalidate",
        range.as_deref(),
    )
    .await
}
/// Eventos de cambio en las carpetas registradas (NDJSON). El frontend los
/// usa para refrescar la vista afectada sin que el usuario recargue.
async fn library_events(State(state): State<AppState>) -> ApiResult<Response> {
    let Some(watcher) = state.watcher.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "La actualización automática no está disponible en este sistema",
        ));
    };
    let receiver = watcher.subscribe();
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        match receiver.recv().await {
            Ok(paths) => {
                let line = serde_json::json!({ "changed": paths }).to_string() + "\n";
                Some((Ok::<Bytes, Infallible>(Bytes::from(line)), receiver))
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                let line =
                    serde_json::json!({ "changed": [], "overflow": true }).to_string() + "\n";
                Some((Ok(Bytes::from(line)), receiver))
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Portada de cada tarjeta de carpeta del explorador raíz.
async fn folder_covers(
    State(state): State<AppState>,
    Json(request): Json<FolderCoversRequest>,
) -> ApiResult<Json<FolderCoversResponse>> {
    if request.folders.len() > 500 {
        return Err(ApiError::bad_request(
            "Demasiadas carpetas en una sola petición (máximo 500)",
        ));
    }
    let roots = state.visible_roots().await;
    let mut covers = HashMap::new();
    for folder in request.folders {
        if !is_clean_absolute(&folder) || !folder_covered(&folder, &roots) {
            continue;
        }
        let cover = state.scanner.cover_for_folder(&folder);
        covers.insert(folder, cover);
    }
    Ok(Json(FolderCoversResponse { covers }))
}

async fn serve_thumb(
    State(state): State<AppState>,
    Query(query): Query<ThumbQuery>,
) -> ApiResult<Response> {
    let path = parse_clean_path(&query.path)?;
    authorize_existing_photo(&state, &path).await?;
    let height = query.h.unwrap_or(DEFAULT_THUMB_HEIGHT);
    ThumbService::validate_height(height).map_err(thumb_error)?;

    if view_token_is_stale(&state, query.vt.as_deref()) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    // Una miniatura ya generada se sirve directamente, sin esperar al
    // limitador que solo protege la generación (decodificación + CPU).
    if let Some(cached) = state.thumbs.cached_thumbnail_path(&path, height) {
        return stream_file(
            &cached,
            "image/webp",
            "public, max-age=31536000, immutable",
            None,
        )
        .await;
    }
    let permit = state
        .thumb_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|error| internal("El limitador de miniaturas falló", error))?;
    if view_token_is_stale(&state, query.vt.as_deref()) {
        drop(permit);
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let service = Arc::clone(&state.thumbs);
    let cached = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        service.ensure_thumbnail_blocking(&path, height)
    })
    .await
    .map_err(|error| internal("La generación de la miniatura falló", error))?
    .map_err(thumb_error)?;

    stream_file(
        &cached,
        "image/webp",
        "public, max-age=31536000, immutable",
        None,
    )
    .await
}

/// Gira la foto 90° guardando la orientación elegida en su EXIF original.
///
/// Solo se modifica la etiqueta `Orientation`; los píxeles no se recodifican.
async fn rotate_photo(
    State(state): State<AppState>,
    Json(request): Json<RotateRequest>,
) -> ApiResult<Json<RotateResponse>> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    if scanner::is_supported_video(&path) {
        return Err(ApiError::bad_request("Los vídeos no se pueden rotar"));
    }
    if !orientation::supports(&path) {
        return Err(ApiError::bad_request(
            "Este formato no permite guardar la orientación. Convierte la foto a JPEG, PNG, WebP o TIFF.",
        ));
    }
    let clockwise = match request.direction.as_str() {
        "cw" => true,
        "ccw" => false,
        _ => return Err(ApiError::bad_request("Dirección de giro no válida")),
    };

    let _guard = state.file_edit_lock.lock().await;
    let target = path.clone();
    let thumbs = Arc::clone(&state.thumbs);
    let (new_orientation, swapped) = tokio::task::spawn_blocking(move || {
        let old_metadata = fs::metadata(&target).ok();
        let current = orientation::current(&target);
        let next = orientation::rotate(current, clockwise);
        orientation::save(&target, next).map(|()| {
            // El mtime no cambia al girar: se borran las miniaturas viejas
            // para que se regeneren con la orientación nueva.
            if let Some(metadata) = &old_metadata {
                thumbs.invalidate_source(&target, metadata);
            }
            (next, (current >= 5) != (next >= 5))
        })
    })
    .await
    .map_err(|error| internal("El giro de la foto falló", error))?
    .map_err(ApiError::bad_request)?;

    state.scanner.invalidate(std::slice::from_ref(&path));
    let modified_ms = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default();

    Ok(Json(RotateResponse {
        orientation: new_orientation,
        modified_ms,
        swapped,
    }))
}

/// Fecha de modificación del archivo en milisegundos Unix.
fn file_modified_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// Aplica las operaciones del editor de fotos y sustituye el original.
async fn edit_photo(
    State(state): State<AppState>,
    Json(request): Json<PhotoEditRequest>,
) -> ApiResult<Json<PhotoEditResponse>> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    if scanner::is_supported_video(&path) {
        return Err(ApiError::bad_request(
            "Los vídeos se editan con el editor de vídeo.",
        ));
    }
    let format = scanner::photo_format(&path);
    if !photo_edit::supports_format(&format) {
        return Err(ApiError::bad_request(
            "Este formato no se puede editar. Formatos admitidos: JPEG, PNG, WebP y TIFF.",
        ));
    }
    let edit = request.edit.validate().map_err(ApiError::bad_request)?;
    if edit.is_identity() {
        return Err(ApiError::bad_request("No hay cambios que guardar."));
    }

    let (backup_on_edit, jpeg_quality) = {
        let config = state.config.read().await;
        (
            config.preferences.backup_on_edit,
            config.preferences.jpeg_quality,
        )
    };
    let _guard = state.file_edit_lock.lock().await;
    let target = path.clone();
    let original_taken_at = scanner::photo_taken_at(&path);
    let (width, height, backup) = tokio::task::spawn_blocking(move || {
        let backup = photo_edit::save(
            &target,
            &edit,
            &format,
            original_taken_at,
            backup_on_edit,
            jpeg_quality,
        )?;
        let dimensions = image::image_dimensions(&target)
            .map_err(|error| format!("No se pudieron leer las dimensiones de la foto: {error}"))?;
        Ok::<_, String>((dimensions.0, dimensions.1, backup))
    })
    .await
    .map_err(|error| internal("La edición de la foto falló", error))?
    .map_err(ApiError::bad_request)?;

    state.scanner.invalidate(std::slice::from_ref(&path));
    let metadata =
        fs::metadata(&path).map_err(|error| internal("No se pudo leer la foto editada", error))?;
    let taken_at = original_taken_at.unwrap_or_else(|| file_modified_ms(&path) / 1000);
    Ok(Json(PhotoEditResponse {
        modified_ms: file_modified_ms(&path),
        width,
        height,
        taken_at,
        size_bytes: metadata.len(),
        orientation: 1,
        backup,
    }))
}

/// Clave de caché de una versión preparada: ruta, tamaño y fecha.
fn video_cache_key(metadata: &fs::Metadata, path: &Path) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(&metadata.len().to_le_bytes());
    if let Ok(modified) = metadata.modified() {
        if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
            hasher.update(&duration.as_secs().to_le_bytes());
            hasher.update(&duration.subsec_nanos().to_le_bytes());
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Borra los vídeos preparados más antiguos si la caché supera el límite.
fn trim_video_cache(dir: &Path, max_bytes: u64) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = read_dir
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            let used = metadata
                .modified()
                .unwrap_or(std::time::UNIX_EPOCH)
                .max(metadata.accessed().unwrap_or(std::time::UNIX_EPOCH));
            Some((entry.path(), metadata.len(), used))
        })
        .collect();
    let mut total: u64 = entries.iter().map(|entry| entry.1).sum();
    if total <= max_bytes {
        return;
    }
    entries.sort_by_key(|entry| entry.2);
    for (path, size, _) in entries {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// Prepara una versión compatible de un vídeo (vídeo copiado, audio AAC/Opus)
/// y la guarda en caché. Responde NDJSON con progreso y la URL final.
async fn prepare_video(
    State(state): State<AppState>,
    Json(request): Json<VideoPrepareRequest>,
) -> ApiResult<Response> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    if !scanner::is_supported_video(&path) {
        return Err(ApiError::bad_request("El archivo no es un vídeo."));
    }
    if !media::tool_available("ffmpeg") || !media::tool_available("ffprobe") {
        return Err(ApiError::bad_request(
            "La preparación de vídeo necesita ffmpeg y ffprobe.",
        ));
    }
    let metadata = fs::metadata(&path)
        .map_err(|error| ApiError::bad_request(format!("No se pudo leer el vídeo: {error}")))?;
    let key = video_cache_key(&metadata, &path);
    let cache_dir = state.paths.video_cache_dir();
    for extension in ["mp4", "webm"] {
        let cached = cache_dir.join(format!("{key}.{extension}"));
        if cached.is_file() {
            let line = serde_json::json!({
                "done": true,
                "url": format!("/api/video/prepared/{key}.{extension}"),
            })
            .to_string()
                + "\n";
            return Ok(ndjson_response(futures_util::stream::once(async move {
                Ok::<Bytes, Infallible>(Bytes::from(line))
            })));
        }
    }

    let meta = media::probe_video(&path).ok_or_else(|| {
        ApiError::bad_request("No se pudieron leer los datos del vídeo con ffprobe.")
    })?;
    let duration_ms = meta
        .duration_ms
        .ok_or_else(|| ApiError::bad_request("No se pudo leer la duración del vídeo."))?;
    if duration_ms <= 0 {
        return Err(ApiError::bad_request("La duración del vídeo no es válida."));
    }
    let webm = matches!(
        meta.video_codec.as_deref(),
        Some("vp8") | Some("vp9") | Some("av1")
    );
    let extension = if webm { "webm" } else { "mp4" };

    let guard = state.file_edit_lock.clone().lock_owned().await;
    let (progress_tx, progress_rx) = mpsc::channel::<f64>(8);
    let (done_tx, done_rx) = oneshot::channel::<Result<String, JobError>>();
    let target = cache_dir.join(format!("{key}.{extension}"));
    let temp = cache_dir.join(format!(".{key}.{extension}.tmp"));
    let source = path.clone();
    let cache_for_task = cache_dir.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let _ = fs::create_dir_all(&cache_for_task);
        let _ = fs::remove_file(&temp);
        let result = encode_compatible_video(&source, &temp, webm, duration_ms, progress_tx).await;
        let result = match result {
            Ok(()) => match fs::rename(&temp, &target) {
                Ok(()) => {
                    trim_video_cache(&cache_for_task, VIDEO_CACHE_LIMIT_BYTES);
                    Ok(format!("/api/video/prepared/{key}.{extension}"))
                }
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    Err(JobError::Failed(format!(
                        "No se pudo guardar el vídeo preparado: {error}"
                    )))
                }
            },
            Err(error) => {
                let _ = fs::remove_file(&temp);
                Err(error)
            }
        };
        let _ = done_tx.send(result);
    });

    let stream = futures_util::stream::unfold(
        (progress_rx, Some(done_rx), false),
        |(mut progress, mut done, finished)| async move {
            if finished {
                return None;
            }
            match progress.recv().await {
                Some(value) => {
                    let line = serde_json::json!({ "progress": value }).to_string() + "\n";
                    Some((
                        Ok::<Bytes, Infallible>(Bytes::from(line)),
                        (progress, done, false),
                    ))
                }
                None => {
                    let payload = match done.take() {
                        Some(receiver) => match receiver.await {
                            Ok(Ok(url)) => serde_json::json!({ "done": true, "url": url }),
                            Ok(Err(JobError::Cancelled)) => {
                                serde_json::json!({ "cancelled": true })
                            }
                            Ok(Err(JobError::Failed(message))) => {
                                serde_json::json!({ "done": false, "error": message })
                            }
                            Err(_) => serde_json::json!({
                                "done": false,
                                "error": "La preparación del vídeo se interrumpió."
                            }),
                        },
                        None => serde_json::json!({
                            "done": false,
                            "error": "La preparación del vídeo se interrumpió."
                        }),
                    };
                    let line = payload.to_string() + "\n";
                    Some((
                        Ok::<Bytes, Infallible>(Bytes::from(line)),
                        (progress, None, true),
                    ))
                }
            }
        },
    );
    Ok(ndjson_response(stream))
}

/// Remuxea copiando el vídeo y recodificando el audio a un formato compatible.
async fn encode_compatible_video(
    source: &Path,
    temp: &Path,
    webm: bool,
    duration_ms: i64,
    progress: mpsc::Sender<f64>,
) -> Result<(), JobError> {
    let program = media::ffmpeg_program();
    let mut command = tokio::process::Command::new(program);
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-y")
        .arg("-i")
        .arg(source)
        .arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-sn")
        .arg("-dn")
        .arg("-c:v")
        .arg("copy");
    if webm {
        command
            .arg("-c:a")
            .arg("libopus")
            .arg("-b:a")
            .arg("160k")
            .arg("-f")
            .arg("webm");
    } else {
        command
            .arg("-c:a")
            .arg("aac")
            .arg("-ac")
            .arg("2")
            .arg("-b:a")
            .arg("192k")
            .arg("-movflags")
            .arg("+faststart")
            .arg("-f")
            .arg("mp4");
    }
    command
        .arg("-progress")
        .arg("pipe:1")
        .arg("-nostats")
        .arg(temp)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| JobError::Failed(format!("No se pudo iniciar ffmpeg: {error}")))?;
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buffer = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut buffer).await;
        }
        buffer
    });
    let total = duration_ms as f64 / 1000.0;
    let mut cancelled = false;
    if let Some(stdout) = child.stdout.take() {
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            let value = trimmed
                .strip_prefix("out_time_us=")
                .or_else(|| trimmed.strip_prefix("out_time_ms="));
            if let Some(value) = value {
                if let Ok(micros) = value.trim().parse::<f64>() {
                    let percent = (micros / 1_000_000.0 / total).clamp(0.0, 1.0);
                    if progress.try_send(percent).is_err() && progress.is_closed() {
                        cancelled = true;
                        break;
                    }
                }
            }
        }
    }
    if cancelled {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = stderr_task.await;
        return Err(JobError::Cancelled);
    }
    let status = child
        .wait()
        .await
        .map_err(|error| JobError::Failed(format!("ffmpeg no terminó: {error}")))?;
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr);
        let last = message
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("ffmpeg devolvió un error");
        return Err(JobError::Failed(format!(
            "No se pudo preparar el vídeo: {}",
            last.trim().chars().take(300).collect::<String>()
        )));
    }
    Ok(())
}

fn ndjson_response<S>(stream: S) -> Response
where
    S: futures_util::Stream<Item = Result<Bytes, Infallible>> + Send + 'static,
{
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Sirve una versión preparada con soporte de rangos.
async fn serve_prepared_video(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (id, extension) = name.split_once('.').unwrap_or((name.as_str(), "mp4"));
    if id.len() != 64 || !id.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err(ApiError::bad_request("Identificador de vídeo no válido"));
    }
    let content_type = match extension {
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => return Err(ApiError::bad_request("Extensión de vídeo no válida")),
    };
    let path = state
        .paths
        .video_cache_dir()
        .join(format!("{id}.{extension}"));
    if !path.is_file() {
        return Err(ApiError::not_found("El vídeo preparado ya no existe"));
    }
    let range = header_range(&headers);
    stream_file(
        &path,
        content_type,
        "private, max-age=31536000, immutable",
        range.as_deref(),
    )
    .await
}

/// Edita un vídeo con `ffmpeg` y devuelve el progreso en NDJSON.
///
/// Si el cliente cierra la conexión (cancelar en la interfaz), el canal de
/// progreso se cierra y el trabajo mata `ffmpeg` y borra el temporal.
async fn edit_video(
    State(state): State<AppState>,
    Json(request): Json<VideoEditRequest>,
) -> ApiResult<Response> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    if !scanner::is_supported_video(&path) {
        return Err(ApiError::bad_request("El archivo no es un vídeo."));
    }
    let format = scanner::photo_format(&path);
    if !video_edit::supports_format(&format) {
        return Err(ApiError::bad_request(
            "Este formato de vídeo no se puede editar todavía. Formatos admitidos: MP4, M4V, MOV, WebM, MKV, AVI, OGV y OGG.",
        ));
    }
    if !media::tool_available("ffmpeg") || !media::tool_available("ffprobe") {
        return Err(ApiError::bad_request(
            "La edición de vídeo necesita ffmpeg y ffprobe. Instálalos o usa el AppImage con ffmpeg incluido.",
        ));
    }
    let meta = media::probe_video(&path).ok_or_else(|| {
        ApiError::bad_request("No se pudieron leer los datos del vídeo con ffprobe.")
    })?;
    let duration_ms = meta
        .duration_ms
        .ok_or_else(|| ApiError::bad_request("No se pudo leer la duración del vídeo."))?;
    if meta.width == 0 || meta.height == 0 {
        return Err(ApiError::bad_request(
            "No se pudieron leer las dimensiones del vídeo.",
        ));
    }
    let edit = request
        .edit
        .validate(duration_ms)
        .map_err(ApiError::bad_request)?;
    if !edit.has_changes(duration_ms) {
        return Err(ApiError::bad_request("No hay cambios que guardar."));
    }

    // `lock_owned` permite que el bloqueo viva dentro de la tarea del trabajo
    // mientras la respuesta se envía por partes.
    let (backup_on_edit, video_quality) = {
        let config = state.config.read().await;
        (
            config.preferences.backup_on_edit,
            config.preferences.video_quality,
        )
    };
    let guard = state.file_edit_lock.clone().lock_owned().await;
    let (progress_tx, progress_rx) = mpsc::channel::<f64>(8);
    let (done_tx, done_rx) = oneshot::channel::<Result<VideoEditResult, JobError>>();
    let target = path.clone();
    let scanner = Arc::clone(&state.scanner);
    let width = meta.width;
    let height = meta.height;
    tokio::spawn(async move {
        let _guard = guard;
        let result = match video_edit::run_job(
            &target,
            &format,
            &edit,
            width,
            height,
            video_edit::EditOptions {
                backup: backup_on_edit,
                quality: video_quality,
            },
            progress_tx,
        )
        .await
        {
            Ok(backup) => {
                scanner.invalidate(std::slice::from_ref(&target));
                let meta = media::probe_video(&target);
                Ok(VideoEditResult {
                    modified_ms: file_modified_ms(&target),
                    width: meta.as_ref().map(|meta| meta.width).unwrap_or_default(),
                    height: meta.as_ref().map(|meta| meta.height).unwrap_or_default(),
                    duration_ms: meta.and_then(|meta| meta.duration_ms),
                    size_bytes: fs::metadata(&target)
                        .map(|meta| meta.len())
                        .unwrap_or_default(),
                    backup,
                })
            }
            Err(error) => Err(error),
        };
        let _ = done_tx.send(result);
    });

    let stream = futures_util::stream::unfold(
        (progress_rx, Some(done_rx), false),
        |(mut progress, mut done, finished)| async move {
            if finished {
                return None;
            }
            match progress.recv().await {
                Some(value) => {
                    let line = serde_json::json!({ "progress": value }).to_string() + "\n";
                    Some((
                        Ok::<Bytes, Infallible>(Bytes::from(line)),
                        (progress, done, false),
                    ))
                }
                None => {
                    let result = match done.take() {
                        Some(receiver) => receiver.await,
                        None => Ok(Ok(VideoEditResult {
                            modified_ms: 0,
                            width: 0,
                            height: 0,
                            duration_ms: None,
                            size_bytes: 0,
                            backup: None,
                        })),
                    };
                    let payload = match result {
                        Ok(Ok(info)) => serde_json::json!({ "done": true, "result": info }),
                        Ok(Err(JobError::Cancelled)) => serde_json::json!({ "cancelled": true }),
                        Ok(Err(JobError::Failed(message))) => {
                            serde_json::json!({ "done": false, "error": message })
                        }
                        Err(_) => serde_json::json!({
                            "done": false,
                            "error": "La edición del vídeo se interrumpió."
                        }),
                    };
                    let line = payload.to_string() + "\n";
                    Some((
                        Ok::<Bytes, Infallible>(Bytes::from(line)),
                        (progress, None, true),
                    ))
                }
            }
        },
    );
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

// ---------------------------------------------------------------------------
// Álbumes virtuales
// ---------------------------------------------------------------------------

async fn list_albums(
    State(state): State<AppState>,
    Query(query): Query<ViewTokenQuery>,
) -> Json<AlbumsResponse> {
    apply_view_token(&state, query.vt.as_deref());
    let store = state.albums.read().await.clone();
    let hidden = state.hidden_roots(true).await;
    let albums = summarize_albums(store, hidden).await;
    Json(AlbumsResponse { albums })
}

async fn create_album(
    State(state): State<AppState>,
    Json(request): Json<AlbumNameRequest>,
) -> ApiResult<(StatusCode, Json<AlbumResponse>)> {
    let now = storage::now_rfc3339();
    let mut guard = state.albums.write().await;
    let mut next = guard.clone();
    let album_id = next
        .create(&request.name, &now)
        .map_err(|error| ApiError::bad_request(error.to_string()))?
        .id
        .clone();
    albums::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar albums.json", error))?;
    *guard = next;
    let hidden = state.hidden_roots(true).await;
    let summary = summarize_one(&guard, &album_id, &hidden)?;
    Ok((StatusCode::CREATED, Json(AlbumResponse { album: summary })))
}

async fn rename_album(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
    Json(request): Json<AlbumNameRequest>,
) -> ApiResult<Json<AlbumResponse>> {
    let now = storage::now_rfc3339();
    let mut guard = state.albums.write().await;
    let mut next = guard.clone();
    next.rename(&album_id, &request.name, &now)
        .map_err(|error| match error {
            albums::AlbumError::UnknownAlbum(_) => ApiError::not_found(error.to_string()),
            _ => ApiError::bad_request(error.to_string()),
        })?;
    albums::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar albums.json", error))?;
    *guard = next;
    let hidden = state.hidden_roots(true).await;
    let summary = summarize_one(&guard, &album_id, &hidden)?;
    Ok(Json(AlbumResponse { album: summary }))
}

/// Fija a mano la portada del álbum (una de sus fotos) o la quita.
async fn set_album_cover(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
    Json(request): Json<AlbumCoverRequest>,
) -> ApiResult<Json<AlbumResponse>> {
    let now = storage::now_rfc3339();
    let mut guard = state.albums.write().await;
    let mut next = guard.clone();
    next.set_cover(&album_id, request.path, &now)
        .map_err(|error| match error {
            albums::AlbumError::UnknownAlbum(_) => ApiError::not_found(error.to_string()),
            _ => ApiError::bad_request(error.to_string()),
        })?;
    albums::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar albums.json", error))?;
    *guard = next;
    let hidden = state.hidden_roots(true).await;
    let summary = summarize_one(&guard, &album_id, &hidden)?;
    Ok(Json(AlbumResponse { album: summary }))
}

async fn delete_album(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
) -> ApiResult<Json<serde_json::Value>> {
    // Bloqueo en el mismo orden que el resto de operaciones que tocan ambos.
    let mut config_guard = state.config.write().await;
    let mut albums_guard = state.albums.write().await;

    let mut next_albums = albums_guard.clone();
    next_albums.delete(&album_id).map_err(|error| match error {
        albums::AlbumError::UnknownAlbum(_) => ApiError::not_found(error.to_string()),
        _ => ApiError::bad_request(error.to_string()),
    })?;

    let mut next_config = config_guard.clone();
    let reset_default = matches!(
        &next_config.default_view,
        DefaultView::Album { album_id: current } if current == &album_id
    );
    if reset_default {
        next_config.default_view = DefaultView::All;
    }

    albums::save(&state.paths, &next_albums)
        .map_err(|error| internal("No se pudo guardar albums.json", error))?;
    if reset_default {
        if let Err(error) = config::save(&state.paths, &next_config) {
            // Revertir el archivo de álbumes para no dejar estado incoherente.
            let _ = albums::save(&state.paths, &albums_guard);
            return Err(internal("No se pudo guardar config.json", error));
        }
    }

    *albums_guard = next_albums;
    *config_guard = next_config;
    Ok(Json(serde_json::json!({
        "deleted": true,
        "album_id": album_id,
    })))
}

async fn get_album_photos(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
    Query(query): Query<ViewTokenQuery>,
) -> ApiResult<Json<AlbumPhotosResponse>> {
    apply_view_token(&state, query.vt.as_deref());
    let (_, store) = state.snapshot().await;
    let album = store
        .get(&album_id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("El álbum no existe: {album_id}")))?;

    let hidden = state.hidden_roots(true).await;
    let mut missing = Vec::new();
    let mut refs = Vec::new();
    for item in &album.items {
        if hidden.iter().any(|folder| item.path.starts_with(folder)) {
            continue;
        }
        match albums::item_missing_reason(item) {
            Some(reason) => missing.push(MissingItem {
                path: item.path.clone(),
                folder: item.folder.clone(),
                added_at: item.added_at.clone(),
                reason,
                message: reason.message(),
            }),
            None => refs.push(PhotoRef {
                path: item.path.clone(),
                folder: item.folder.clone(),
            }),
        }
    }

    let roots = state.visible_roots().await;
    let photos = state
        .scanner
        .photos_for_refs(refs.clone(), roots)
        .await;
    let found: HashSet<&Path> = photos.iter().map(|photo| photo.path.as_path()).collect();
    for reference in &refs {
        if !found.contains(reference.path.as_path()) {
            let added_at = album
                .items
                .iter()
                .find(|item| item.path == reference.path && item.folder == reference.folder)
                .map(|item| item.added_at.clone())
                .unwrap_or_default();
            missing.push(MissingItem {
                path: reference.path.clone(),
                folder: reference.folder.clone(),
                added_at,
                reason: MissingReason::MissingFile,
                message: MissingReason::MissingFile.message(),
            });
        }
    }

    let mut previews: Vec<AlbumPreview> = photos
        .iter()
        .take(4)
        .map(|photo| AlbumPreview {
            path: photo.path.clone(),
            modified_ms: photo.modified_ms,
        })
        .collect();
    let manual_cover = album
        .cover
        .clone()
        .filter(|cover| album.items.iter().any(|item| &item.path == cover));
    if let Some(cover) = &manual_cover {
        previews.retain(|preview| &preview.path != cover);
        previews.insert(0, preview_for_path(cover));
        previews.truncate(4);
    }
    let summary = AlbumSummary {
        id: album.id,
        name: album.name,
        created_at: album.created_at,
        updated_at: album.updated_at,
        item_count: photos.len() + missing.len(),
        available_count: photos.len(),
        missing_count: missing.len(),
        cover_path: manual_cover
            .clone()
            .or_else(|| photos.first().map(|photo| photo.path.clone())),
        manual_cover,
        previews,
    };

    Ok(Json(AlbumPhotosResponse {
        album: summary,
        photos,
        missing,
    }))
}

async fn add_album_items(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
    Json(request): Json<ItemsRequest>,
) -> ApiResult<Json<AddItemsResponse>> {
    if request.items.len() > MAX_ITEMS_PER_REQUEST {
        return Err(ApiError::bad_request(format!(
            "Demasiadas fotos en una sola petición (máximo {MAX_ITEMS_PER_REQUEST})"
        )));
    }

    let (config, albums_snapshot) = state.snapshot().await;
    let _ = &config;
    let roots = state.visible_roots().await;
    for reference in &request.items {
        if !is_managed_sync(
            &reference.path,
            &reference.folder,
            &roots,
            &albums_snapshot,
        ) {
            return Err(ApiError::bad_request(format!(
                "La foto no pertenece a la biblioteca ni a un álbum: {}",
                reference.path.display()
            )));
        }
    }

    let now = storage::now_rfc3339();
    let mut guard = state.albums.write().await;
    let mut next = guard.clone();
    if !next.contains_album(&album_id) {
        return Err(ApiError::not_found(format!(
            "El álbum no existe: {album_id}"
        )));
    }
    let outcome = next
        .add_items(&album_id, &request.items, &now)
        .map_err(|error| match error {
            albums::AlbumError::UnknownAlbum(_) => ApiError::not_found(error.to_string()),
            _ => ApiError::bad_request(error.to_string()),
        })?;

    if outcome.added > 0 {
        albums::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar albums.json", error))?;
        *guard = next;
    }
    let hidden = state.hidden_roots(true).await;
    let summary = summarize_one(&guard, &album_id, &hidden)?;
    Ok(Json(AddItemsResponse {
        added: outcome.added,
        duplicates: outcome.duplicates,
        unavailable: outcome.unavailable,
        album: summary,
    }))
}

async fn remove_album_items(
    State(state): State<AppState>,
    AxumPath(album_id): AxumPath<String>,
    Json(request): Json<ItemsRequest>,
) -> ApiResult<Json<RemoveItemsResponse>> {
    if request.items.len() > MAX_ITEMS_PER_REQUEST {
        return Err(ApiError::bad_request(format!(
            "Demasiadas fotos en una sola petición (máximo {MAX_ITEMS_PER_REQUEST})"
        )));
    }

    let now = storage::now_rfc3339();
    let mut guard = state.albums.write().await;
    let mut next = guard.clone();
    let removed =
        next.remove_items(&album_id, &request.items, &now)
            .map_err(|error| match error {
                albums::AlbumError::UnknownAlbum(_) => ApiError::not_found(error.to_string()),
                _ => ApiError::bad_request(error.to_string()),
            })?;
    if removed > 0 {
        albums::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar albums.json", error))?;
        *guard = next;
    }
    let hidden = state.hidden_roots(true).await;
    let summary = summarize_one(&guard, &album_id, &hidden)?;
    Ok(Json(RemoveItemsResponse {
        removed,
        album: summary,
    }))
}

/// Fotos marcadas como favoritas (se inspeccionan desde el índice).
async fn list_favorites(State(state): State<AppState>) -> ApiResult<Json<PhotosResponse>> {
    let marks = state.marks.read().await.clone();
    let refs: Vec<PhotoRef> = marks
        .marks
        .iter()
        .filter(|(_, mark)| mark.favorite)
        .map(|(path, _)| PhotoRef {
            folder: path
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf(),
            path: path.clone(),
        })
        .collect();
    let roots = state.visible_roots().await;
    let photos = state.scanner.photos_for_refs(refs, roots).await;
    Ok(Json(PhotosResponse {
        photos,
        warnings: Vec::new(),
    }))
}

#[derive(Serialize)]
struct TagSummary {
    name: String,
    count: usize,
}

#[derive(Serialize)]
struct TagsResponse {
    tags: Vec<TagSummary>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TagQuery {
    tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TagRequest {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TagRenameRequest {
    from: String,
    to: String,
}

/// Etiquetas conocidas y usadas, agrupadas sin distinguir mayúsculas.
fn tags_summary(store: &MarkStore) -> TagsResponse {
    let mut counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for tag in &store.known_tags {
        counts
            .entry(tag.to_lowercase())
            .or_insert_with(|| (tag.clone(), 0));
    }
    for mark in store.marks.values() {
        for tag in &mark.tags {
            let entry = counts
                .entry(tag.to_lowercase())
                .or_insert_with(|| (tag.clone(), 0));
            entry.1 += 1;
        }
    }
    TagsResponse {
        tags: counts
            .into_values()
            .map(|(name, count)| TagSummary { name, count })
            .collect(),
    }
}

async fn list_tags(State(state): State<AppState>) -> Json<TagsResponse> {
    let store = state.marks.read().await;
    Json(tags_summary(&store))
}

/// Renombra (o fusiona) una etiqueta en el registro y en las fotos.
async fn rename_tag(
    State(state): State<AppState>,
    Json(request): Json<TagRenameRequest>,
) -> ApiResult<Json<TagsResponse>> {
    let mut guard = state.marks.write().await;
    let mut next = guard.clone();
    let renamed = next
        .rename_tag(&request.from, &request.to)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if renamed {
        marks::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar marks.json", error))?;
        *guard = next;
    }
    Ok(Json(tags_summary(&guard)))
}

/// Elimina una etiqueta del registro y de todas las fotos.
async fn delete_tag(
    State(state): State<AppState>,
    Json(request): Json<TagRequest>,
) -> ApiResult<Json<TagsResponse>> {
    let mut guard = state.marks.write().await;
    let mut next = guard.clone();
    if next.remove_tag(&request.name) {
        marks::save(&state.paths, &next)
            .map_err(|error| internal("No se pudo guardar marks.json", error))?;
        *guard = next;
    }
    Ok(Json(tags_summary(&guard)))
}

/// Crea una etiqueta aunque todavía no esté asignada a ninguna foto.
async fn create_tag(
    State(state): State<AppState>,
    Json(request): Json<TagRequest>,
) -> ApiResult<Json<TagsResponse>> {
    let name = marks::normalize_tag(&request.name)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let mut guard = state.marks.write().await;
    let mut next = guard.clone();
    next.register_tags([name]);
    marks::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar marks.json", error))?;
    *guard = next;
    Ok(Json(tags_summary(&guard)))
}

/// Fotos que llevan una etiqueta concreta.
async fn tag_photos(
    State(state): State<AppState>,
    Query(query): Query<TagQuery>,
) -> ApiResult<Json<PhotosResponse>> {
    let tag = query.tag.trim();
    if tag.is_empty() {
        return Err(ApiError::bad_request("La etiqueta no puede estar vacía"));
    }
    let marks = state.marks.read().await.clone();
    let refs: Vec<PhotoRef> = marks
        .marks
        .iter()
        .filter(|(_, mark)| mark.tags.iter().any(|item| item.eq_ignore_ascii_case(tag)))
        .map(|(path, _)| PhotoRef {
            folder: path
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf(),
            path: path.clone(),
        })
        .collect();
    let roots = state.visible_roots().await;
    let photos = state.scanner.photos_for_refs(refs, roots).await;
    Ok(Json(PhotosResponse {
        photos,
        warnings: Vec::new(),
    }))
}

async fn list_marks(State(state): State<AppState>) -> Json<serde_json::Value> {
    let hidden = state.hidden_roots(true).await;
    let mut marks = state.marks.read().await.marks.clone();
    marks.retain(|path, _| !hidden.iter().any(|folder| path.starts_with(folder)));
    Json(serde_json::json!({ "marks": marks }))
}

/// Guarda favorito, estrellas y etiquetas de una foto (sin tocar el archivo).
async fn set_mark(
    State(state): State<AppState>,
    Json(request): Json<MarkRequest>,
) -> ApiResult<Json<MarkResponse>> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    let mark = request
        .mark
        .normalized()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let mut guard = state.marks.write().await;
    let mut next = guard.clone();
    let tags = mark.tags.clone();
    next.set(path.clone(), mark);
    next.register_tags(tags);
    marks::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar marks.json", error))?;
    *guard = next;
    Ok(Json(MarkResponse {
        path: path.clone(),
        mark: guard.get(&path).cloned(),
    }))
}

// ---------------------------------------------------------------------------
// Papelera
// ---------------------------------------------------------------------------

async fn trash_photos(
    State(state): State<AppState>,
    Json(request): Json<TrashRequest>,
) -> ApiResult<Json<TrashResponse>> {
    if request.items.is_empty() {
        return Ok(Json(TrashResponse {
            results: Vec::new(),
            trashed: 0,
            failed: 0,
        }));
    }
    if request.items.len() > MAX_ITEMS_PER_REQUEST {
        return Err(ApiError::bad_request(format!(
            "Demasiadas fotos en una sola petición (máximo {MAX_ITEMS_PER_REQUEST})"
        )));
    }

    let (config, albums) = state.snapshot().await;
    let _ = &config;
    let roots = state.visible_roots().await;
    let items = request.items;

    let (results, trashed_paths) = tokio::task::spawn_blocking(move || {
        let mut results = Vec::with_capacity(items.len());
        let mut trashed_paths = Vec::new();

        for reference in items {
            let path = reference.path;
            let valid_shape = is_clean_absolute(&path)
                && path.parent() == Some(reference.folder.as_path())
                && albums::check_reference(&path, &reference.folder).is_ok();
            if !valid_shape {
                results.push(TrashItemResult {
                    path,
                    ok: false,
                    error: Some("La ruta exacta ya no existe o no es válida".to_string()),
                });
                continue;
            }
            if !is_managed_sync(&path, &reference.folder, &roots, &albums) {
                results.push(TrashItemResult {
                    path,
                    ok: false,
                    error: Some("La foto no pertenece a la biblioteca ni a un álbum".to_string()),
                });
                continue;
            }

            match trash::delete(&path) {
                Ok(()) => {
                    trashed_paths.push(path.clone());
                    results.push(TrashItemResult {
                        path,
                        ok: true,
                        error: None,
                    });
                }
                Err(error) => {
                    results.push(TrashItemResult {
                        path,
                        ok: false,
                        error: Some(format!("No se pudo mover a la papelera: {error}")),
                    });
                }
            }
        }
        (results, trashed_paths)
    })
    .await
    .map_err(|error| internal("El envío a la papelera falló", error))?;

    // Las referencias de álbum no se modifican: quedarán como rutas faltantes.
    state.scanner.invalidate(&trashed_paths);

    let trashed = results.iter().filter(|result| result.ok).count();
    let failed = results.len() - trashed;
    Ok(Json(TrashResponse {
        results,
        trashed,
        failed,
    }))
}

// ---------------------------------------------------------------------------
// Respaldo y restauración
// ---------------------------------------------------------------------------

async fn backup_json(state: &AppState) -> ApiResult<String> {
    let (config, albums) = state.snapshot().await;
    let marks = state.marks.read().await.clone();
    let faces = state.faces.read().await.clone();
    let backup = backup::build_backup(&config, &albums, &marks, &faces)
        .map_err(|error| internal("No se pudo preparar el respaldo", error))?;
    backup::to_pretty_json(&backup)
        .map_err(|error| internal("No se pudo serializar el respaldo", error))
}

async fn export_backup(State(state): State<AppState>) -> ApiResult<Response> {
    let json = backup_json(&state).await?;
    let filename = format!(
        "visor_fotos_respaldo_{}.json",
        Local::now().format("%Y%m%d-%H%M%S")
    );
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = Response::new(Body::from(json));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("el nombre de archivo es ASCII"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn save_backup(State(state): State<AppState>) -> ApiResult<Json<SaveBackupResponse>> {
    let json = backup_json(&state).await?;
    let default_name = format!(
        "visor_fotos_respaldo_{}.json",
        Local::now().format("%Y%m%d-%H%M%S")
    );

    let _dialog = state.dialog_lock.lock().await;
    let saved = tokio::task::spawn_blocking(move || -> Result<Option<PathBuf>, String> {
        let picked = rfd::FileDialog::new()
            .set_title("Guardar respaldo de Visor de Fotos")
            .add_filter("Respaldo JSON", &["json"])
            .set_file_name(default_name)
            .save_file();
        let Some(mut path) = picked else {
            return Ok(None);
        };
        if path.extension().is_none() {
            path.set_extension("json");
        }
        storage::atomic_write_bytes(&path, json.as_bytes()).map_err(|error| error.to_string())?;
        Ok(Some(path))
    })
    .await
    .map_err(|error| internal("El diálogo de guardado falló", error))?
    .map_err(|error| internal("No se pudo guardar el respaldo", error))?;

    Ok(Json(SaveBackupResponse {
        cancelled: saved.is_none(),
        path: saved,
    }))
}

async fn restore_from_json(state: &AppState, json: &str) -> ApiResult<RestoreResponse> {
    let backup =
        backup::parse_backup(json).map_err(|error| ApiError::bad_request(error.to_string()))?;

    // Bloqueo en el orden global: configuración, álbumes, marcadores y rostros.
    let mut config_guard = state.config.write().await;
    let mut albums_guard = state.albums.write().await;
    let mut marks_guard = state.marks.write().await;
    let mut faces_guard = state.faces.write().await;
    let outcome = backup::restore_backup(
        &state.paths,
        &config_guard,
        &albums_guard,
        &marks_guard,
        &faces_guard,
        &backup,
    )
    .map_err(|error| match error {
        BackupError::Io(message) => ApiError::internal(message),
        other => ApiError::bad_request(other.to_string()),
    })?;

    *config_guard = backup.config.clone();
    *albums_guard = backup.albums.clone();
    *marks_guard = backup.marks.clone();
    *faces_guard = backup.faces.clone();
    if let Some(watcher) = &state.watcher {
        let roots = state.roots_without_locked(&config_guard.folders).await;
        watcher.sync_roots(&roots);
    }
    let resolved = resolve_default_view(&config_guard, &albums_guard);

    Ok(RestoreResponse {
        cancelled: false,
        restored: true,
        pre_restore_files: outcome.pre_restore_files,
        config: Some(backup.config),
        resolved_default_view: Some(resolved.view),
        default_view_warning: resolved.warning,
    })
}

async fn restore_backup_json(
    State(state): State<AppState>,
    body: String,
) -> ApiResult<Json<RestoreResponse>> {
    Ok(Json(restore_from_json(&state, &body).await?))
}

async fn restore_backup_file(State(state): State<AppState>) -> ApiResult<Json<RestoreResponse>> {
    let _dialog = state.dialog_lock.lock().await;
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Elegir respaldo de Visor de Fotos")
            .add_filter("Respaldo JSON", &["json"])
            .pick_file()
    })
    .await
    .map_err(|error| internal("El diálogo de restauración falló", error))?;

    let Some(path) = picked else {
        return Ok(Json(RestoreResponse {
            cancelled: true,
            restored: false,
            pre_restore_files: Vec::new(),
            config: None,
            resolved_default_view: None,
            default_view_warning: None,
        }));
    };

    let metadata = fs::metadata(&path)
        .map_err(|error| ApiError::bad_request(format!("No se pudo leer el respaldo: {error}")))?;
    if metadata.len() > MAX_BACKUP_BYTES {
        return Err(ApiError::bad_request(format!(
            "El respaldo supera el tamaño máximo permitido ({} MB)",
            MAX_BACKUP_BYTES / (1024 * 1024)
        )));
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| ApiError::bad_request(format!("No se pudo leer el respaldo: {error}")))?;
    Ok(Json(restore_from_json(&state, &text).await?))
}

// ---------------------------------------------------------------------------
// Rostros
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct FaceCoverResponse {
    path: PathBuf,
    index: usize,
    mtime: u64,
}

#[derive(Serialize)]
struct FaceGroupResponse {
    key: String,
    name: Option<String>,
    count: usize,
    photos: usize,
    cover: Option<FaceCoverResponse>,
}

#[derive(Serialize)]
struct FacesResponse {
    people: Vec<FaceGroupResponse>,
    groups: Vec<FaceGroupResponse>,
    total_faces: usize,
    total_photos: usize,
}

fn face_group(cluster: &faces::FaceCluster) -> FaceGroupResponse {
    FaceGroupResponse {
        key: cluster.key.clone(),
        name: cluster.name.clone(),
        count: cluster.members.len(),
        photos: cluster.photos(),
        cover: cluster.cover.as_ref().map(|cover| FaceCoverResponse {
            path: cover.path.clone(),
            index: cover.index,
            mtime: cover.mtime,
        }),
    }
}

/// Personas con nombre y grupos anónimos de caras parecidas.
async fn list_faces(State(state): State<AppState>) -> Json<FacesResponse> {
    let store = state.faces.read().await.clone();
    let embeddings = faces::load_embeddings(&state.paths);
    let clusters = faces::cluster_faces(&store, &embeddings);
    let mut people = Vec::new();
    let mut groups = Vec::new();
    for cluster in &clusters {
        let group = face_group(cluster);
        if group.name.is_some() {
            people.push(group);
        } else {
            groups.push(group);
        }
    }
    let total_faces = store.faces.values().map(|entry| entry.faces.len()).sum();
    Json(FacesResponse {
        people,
        groups,
        total_faces,
        total_photos: store.faces.len(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FacePhotosQuery {
    person: Option<String>,
    cluster: Option<String>,
}

/// Fotos de una persona con nombre o de un grupo de caras.
async fn face_photos(
    State(state): State<AppState>,
    Query(query): Query<FacePhotosQuery>,
) -> ApiResult<Json<PhotosResponse>> {
    let store = state.faces.read().await.clone();
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(person) = query
        .person
        .as_deref()
        .map(str::trim)
        .filter(|person| !person.is_empty())
    {
        for (path, entry) in &store.faces {
            if entry.faces.iter().any(|face| {
                face.person
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(person))
            }) {
                paths.push(path.clone());
            }
        }
    } else if let Some(key) = query.cluster.as_deref() {
        let embeddings = faces::load_embeddings(&state.paths);
        let clusters = faces::cluster_faces(&store, &embeddings);
        let cluster = clusters
            .iter()
            .find(|cluster| cluster.key == key)
            .ok_or_else(|| {
                ApiError::not_found("El grupo de rostros ya no existe; vuelve a abrir Rostros.")
            })?;
        let mut seen = HashSet::new();
        for (path, _) in &cluster.members {
            if seen.insert(path.clone()) {
                paths.push(path.clone());
            }
        }
    } else {
        return Err(ApiError::bad_request(
            "Indica una persona o un grupo de rostros",
        ));
    }
    let refs = paths
        .into_iter()
        .map(|path| PhotoRef {
            folder: path
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf(),
            path,
        })
        .collect();
    let roots = state.visible_roots().await;
    let photos = state.scanner.photos_for_refs(refs, roots).await;
    Ok(Json(PhotosResponse {
        photos,
        warnings: Vec::new(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonRenameRequest {
    from: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterNameRequest {
    cluster: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonNameQuery {
    name: String,
}

/// Renombra (o fusiona) una persona en todas sus caras.
async fn rename_person(
    State(state): State<AppState>,
    Json(request): Json<PersonRenameRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let affected = next
        .rename_person(&request.from, &request.to)
        .map_err(|error| ApiError::bad_request(error.to_string()))?
        .ok_or_else(|| ApiError::not_found("Esa persona no tiene rostros asignados"))?;
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "renamed": affected })))
}

/// Quita el nombre a una persona (sus caras vuelven a «Sin nombre»).
async fn delete_person(
    State(state): State<AppState>,
    Query(query): Query<PersonNameQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let changed = next.clear_person(&query.name);
    if changed == 0 {
        return Err(ApiError::not_found("Esa persona no tiene rostros asignados"));
    }
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "cleared": changed })))
}

/// Pone nombre a todas las caras de un grupo.
async fn name_cluster(
    State(state): State<AppState>,
    Json(request): Json<ClusterNameRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let embeddings = faces::load_embeddings(&state.paths);
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let clusters = faces::cluster_faces(&next, &embeddings);
    let cluster = clusters
        .iter()
        .find(|cluster| cluster.key == request.cluster)
        .ok_or_else(|| {
            ApiError::not_found("El grupo de rostros ya no existe; vuelve a abrir Rostros.")
        })?
        .clone();
    let assigned = next
        .assign(&request.name, &cluster.members)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "assigned": assigned })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupDeleteRequest {
    cluster: String,
}

#[derive(Serialize)]
struct PersonFaceItem {
    path: PathBuf,
    index: usize,
    mtime: u64,
}

/// Caras asignadas a una persona (para elegir su avatar).
async fn person_faces(
    State(state): State<AppState>,
    Query(query): Query<PersonNameQuery>,
) -> Json<serde_json::Value> {
    let store = state.faces.read().await;
    let mut items = Vec::new();
    'outer: for (path, entry) in &store.faces {
        for (index, face) in entry.faces.iter().enumerate() {
            if face
                .person
                .as_deref()
                .is_some_and(|person| person.eq_ignore_ascii_case(query.name.trim()))
            {
                items.push(PersonFaceItem {
                    path: path.clone(),
                    index,
                    mtime: entry.mtime,
                });
                if items.len() >= 500 {
                    break 'outer;
                }
            }
        }
    }
    Json(serde_json::json!({ "faces": items }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonCoverRequest {
    name: String,
    path: String,
    index: usize,
}

/// Elige a mano la cara que representa a una persona.
async fn set_person_cover(
    State(state): State<AppState>,
    Json(request): Json<PersonCoverRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = parse_clean_path(&request.path)?;
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let belongs = next.faces.get(&path).is_some_and(|entry| {
        entry.faces.get(request.index).is_some_and(|face| {
            face.person
                .as_deref()
                .is_some_and(|person| person.eq_ignore_ascii_case(request.name.trim()))
        })
    });
    if !belongs {
        return Err(ApiError::bad_request(
            "La cara indicada no pertenece a esa persona",
        ));
    }
    next.set_person_cover(&request.name, path, request.index)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Vuelve al avatar automático de la persona.
async fn clear_person_cover(
    State(state): State<AppState>,
    Query(query): Query<PersonNameQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    if !next.clear_person_cover(&query.name) {
        return Err(ApiError::not_found("Esa persona no tiene una foto elegida"));
    }
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonPhotoRequest {
    name: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FaceNameRequest {
    path: String,
    index: usize,
    #[serde(default)]
    name: Option<String>,
}

/// Pone o quita el nombre de una cara concreta (clic en su caja del visor).
async fn name_face(
    State(state): State<AppState>,
    Json(request): Json<FaceNameRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = parse_clean_path(&request.path)?;
    authorize_existing_photo(&state, &path).await?;
    let name = match request.name.map(|name| name.trim().to_string()) {
        Some(name) if !name.is_empty() => {
            Some(faces::normalize_person(&name).map_err(|error| ApiError::bad_request(error.to_string()))?)
        }
        _ => None,
    };
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let entry = next
        .faces
        .get_mut(&path)
        .ok_or_else(|| ApiError::not_found("La foto aún no tiene rostros analizados"))?;
    let face = entry
        .faces
        .get_mut(request.index)
        .ok_or_else(|| ApiError::not_found("La cara ya no existe"))?;
    face.person = name.clone();
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "ok": true, "person": name })))
}

/// Quita una foto de una persona: sus caras dejan de estar asignadas y no
/// vuelven a agruparse con ella. La foto no se toca.
async fn remove_person_photo(
    State(state): State<AppState>,
    Json(request): Json<PersonPhotoRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = parse_clean_path(&request.path)?;
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let indices = next.photo_person_faces(&path, &request.name);
    if indices.is_empty() {
        return Err(ApiError::not_found("Esa foto no tiene caras de esa persona"));
    }
    let members: Vec<(PathBuf, usize)> = indices
        .iter()
        .map(|index| (path.clone(), *index))
        .collect();
    if let Some(entry) = next.faces.get_mut(&path) {
        for index in &indices {
            entry.faces[*index].person = None;
        }
    }
    let mut embeddings = faces::load_embeddings(&state.paths);
    embeddings.detach_faces(&members);
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    let _ = faces::save_embeddings(&state.paths, &embeddings);
    *guard = next;
    Ok(Json(serde_json::json!({ "removed": members.len() })))
}

/// Descarta un grupo de rostros: sus caras dejan de mostrarse y no se
/// vuelven a detectar mientras la foto no cambie. Las fotos no se tocan.
async fn delete_group(
    State(state): State<AppState>,
    Json(request): Json<GroupDeleteRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let embeddings_snapshot = faces::load_embeddings(&state.paths);
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let clusters = faces::cluster_faces(&next, &embeddings_snapshot);
    let cluster = clusters
        .iter()
        .find(|cluster| cluster.key == request.cluster)
        .ok_or_else(|| {
            ApiError::not_found("El grupo de rostros ya no existe; vuelve a abrir Rostros.")
        })?
        .clone();
    let removed = next.remove_faces(&cluster.members);
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    let mut embeddings = embeddings_snapshot;
    embeddings.remove_faces(&cluster.members);
    let _ = faces::save_embeddings(&state.paths, &embeddings);
    *guard = next;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterAssignRequest {
    cluster: String,
    paths: Vec<String>,
    name: String,
}

/// Envía a una persona las caras de un grupo presentes en las fotos indicadas.
async fn assign_cluster_photos(
    State(state): State<AppState>,
    Json(request): Json<ClusterAssignRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    if request.paths.is_empty() {
        return Err(ApiError::bad_request("No hay fotos seleccionadas"));
    }
    if request.paths.len() > MAX_BATCH_MARKS {
        return Err(ApiError::bad_request(format!(
            "Demasiadas fotos en una sola operación (máximo {MAX_BATCH_MARKS})"
        )));
    }
    let mut paths: HashSet<PathBuf> = HashSet::new();
    for raw in &request.paths {
        let path = parse_clean_path(raw)?;
        if state.path_hidden(&path).await {
            return Err(ApiError::not_found("La foto no está disponible"));
        }
        paths.insert(path);
    }
    let embeddings = faces::load_embeddings(&state.paths);
    let mut guard = state.faces.write().await;
    let mut next = guard.clone();
    let clusters = faces::cluster_faces(&next, &embeddings);
    let cluster = clusters
        .iter()
        .find(|cluster| cluster.key == request.cluster)
        .ok_or_else(|| {
            ApiError::not_found("El grupo de rostros ya no existe; vuelve a abrir Rostros.")
        })?;
    let members: Vec<(PathBuf, usize)> = cluster
        .members
        .iter()
        .filter(|(path, _)| paths.contains(path))
        .cloned()
        .collect();
    if members.is_empty() {
        return Err(ApiError::not_found("Ninguna de esas fotos pertenece al grupo"));
    }
    let assigned = next
        .assign(&request.name, &members)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    faces::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar faces.json", error))?;
    *guard = next;
    Ok(Json(serde_json::json!({ "assigned": assigned })))
}

/// Fotos pendientes de analizar (sin entrada fresca de caras y embeddings).
fn pending_face_photos(
    roots: &[PathBuf],
    exclusions: &[String],
    include_hidden: bool,
    store: &FaceStore,
    embeddings: &EmbeddingCache,
) -> Vec<PathBuf> {
    let mut pending = Vec::new();
    for root in roots {
        for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
            if scanner::is_ignored(&entry, include_hidden)
                || scanner::is_excluded(&entry, exclusions)
            {
                continue;
            }
            if !entry.file_type().is_file() || !scanner::is_supported_image(entry.path()) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let fresh = store
                .entry(entry.path())
                .is_some_and(|entry| entry.is_fresh(&metadata))
                && embeddings.is_fresh(entry.path(), &metadata);
            if !fresh {
                pending.push(entry.path().to_path_buf());
            }
        }
    }
    pending.sort();
    pending
}

type AnalyzedPhoto = (FaceEntry, Vec<Vec<f32>>);

/// Analiza una foto en un hilo bloqueante: detecta caras y calcula embeddings.
fn analyze_face_photo(
    engine: &StdMutex<Option<FaceEngine>>,
    models_dir: &Path,
    path: &Path,
) -> Result<Option<AnalyzedPhoto>, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let image = crate::thumbs::decode_image(path).map_err(|error| error.to_string())?;
    let mut guard = engine
        .lock()
        .map_err(|_| "El motor de rostros no está disponible".to_string())?;
    if guard.is_none() {
        *guard = Some(FaceEngine::load(models_dir).map_err(|error| error.to_string())?);
    }
    let detected = guard
        .as_mut()
        .expect("el motor se acaba de cargar")
        .analyze(&image)
        .map_err(|error| error.to_string())?;
    let (mtime, size) = faces::file_stamp(&metadata);
    let entry = FaceEntry {
        mtime,
        size,
        faces: detected
            .iter()
            .map(|face| FaceRecord {
                x: face.x,
                y: face.y,
                width: face.width,
                height: face.height,
                score: face.score,
                person: None,
            })
            .collect(),
    };
    let vectors = detected
        .iter()
        .map(|face| face.embedding.clone())
        .collect();
    Ok(Some((entry, vectors)))
}

/// Analiza las fotos pendientes de la biblioteca y responde NDJSON con progreso.
async fn detect_faces(State(state): State<AppState>) -> ApiResult<Response> {
    if !state.models_dir.is_dir() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Los modelos de rostros no están instalados",
        ));
    }
    if state
        .face_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Ya se están analizando rostros",
        ));
    }
    state.face_cancel.store(false, Ordering::SeqCst);
    let roots = state.visible_roots().await;
    let exclusions = {
        let config = state.config.read().await;
        config.preferences.exclude_patterns.clone()
    };
    let include_hidden = state.scanner.include_hidden();
    let store_snapshot = state.faces.read().await.clone();
    let embeddings = faces::load_embeddings(&state.paths);
    let paths = tokio::task::spawn_blocking({
        let store = store_snapshot.clone();
        let embeddings = embeddings.clone();
        move || pending_face_photos(&roots, &exclusions, include_hidden, &store, &embeddings)
    })
    .await
    .map_err(|error| {
        state.face_running.store(false, Ordering::SeqCst);
        ApiError::internal(format!("El análisis de rostros se interrumpió: {error}"))
    })?;

    let total = paths.len();
    let (tx, rx) = mpsc::channel::<String>(16);
    let task_state = state.clone();
    tokio::spawn(async move {
        let mut store = store_snapshot;
        let mut embeddings = embeddings;
        let mut detected = 0usize;
        let mut faces_found = 0usize;
        let mut touched: HashSet<PathBuf> = HashSet::new();
        for (position, path) in paths.into_iter().enumerate() {
            if task_state.face_cancel.load(Ordering::SeqCst) {
                break;
            }
            let engine = task_state.face_engine.clone();
            let models_dir = task_state.models_dir.clone();
            let path_for_task = path.clone();
            let result = tokio::task::spawn_blocking(move || {
                analyze_face_photo(&engine, &models_dir, &path_for_task)
            })
            .await;
            let line = match result {
                Ok(Ok(Some((entry, vectors)))) => {
                    detected += 1;
                    faces_found += entry.faces.len();
                    touched.insert(path.clone());
                    embeddings.set(path.clone(), entry.mtime, entry.size, vectors);
                    store.set_entry(path.clone(), entry);
                    serde_json::json!({
                        "progress": (position + 1) as f64 / total.max(1) as f64,
                        "done": position + 1,
                        "total": total,
                        "path": path,
                    })
                }
                Ok(Ok(None)) => serde_json::json!({ "done": position + 1, "total": total }),
                Ok(Err(error)) => serde_json::json!({
                    "path": path,
                    "error": error,
                }),
                Err(error) => serde_json::json!({
                    "path": path,
                    "error": format!("El análisis se interrumpió: {error}"),
                }),
            };
            if tx.send(line.to_string() + "\n").await.is_err() {
                task_state.face_cancel.store(true, Ordering::SeqCst);
                break;
            }
        }

        // Se fusionan solo las entradas analizadas: los cambios del usuario
        // (renombres) hechos mientras tanto se conservan.
        {
            let mut guard = task_state.faces.write().await;
            guard.faces.retain(|path, _| path.exists());
            for path in &touched {
                match store.faces.get(path) {
                    Some(entry) => {
                        guard.faces.insert(path.clone(), entry.clone());
                    }
                    None => {
                        guard.faces.remove(path);
                    }
                }
            }
            if let Err(error) = faces::save(&task_state.paths, &guard) {
                let _ = tx
                    .send(
                        serde_json::json!({ "error": format!("No se pudo guardar faces.json: {error}") })
                            .to_string()
                            + "\n",
                    )
                    .await;
            }
        }
        embeddings.entries.retain(|path, _| path.exists());
        let _ = faces::save_embeddings(&task_state.paths, &embeddings);
        let cancelled = task_state.face_cancel.load(Ordering::SeqCst);
        let _ = tx
            .send(
                serde_json::json!({
                    "finished": true,
                    "detected": detected,
                    "faces": faces_found,
                    "total": total,
                    "cancelled": cancelled,
                })
                .to_string()
                    + "\n",
            )
            .await;
        task_state.face_running.store(false, Ordering::SeqCst);
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|line| (Ok::<Bytes, Infallible>(Bytes::from(line)), rx))
    });
    Ok(ndjson_response(stream))
}

/// Detiene el análisis de rostros en curso.
async fn cancel_detection(State(state): State<AppState>) -> Json<serde_json::Value> {
    state.face_cancel.store(true, Ordering::SeqCst);
    Json(serde_json::json!({ "cancelled": true }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FaceAvatarQuery {
    path: String,
    index: usize,
    /// Versión de la foto para invalidar la caché del navegador (no se usa
    /// en el servidor: la clave de caché ya incluye la fecha).
    #[serde(default, rename = "v")]
    _v: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhotoFacesQuery {
    path: String,
}

/// Caras analizadas de una foto (índices estables para el avatar).
async fn photo_faces(
    State(state): State<AppState>,
    Query(query): Query<PhotoFacesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = parse_clean_path(&query.path)?;
    authorize_existing_photo(&state, &path).await?;
    let store = state.faces.read().await;
    let entry = store.entry(&path);
    let people = store.photo_people(&path);
    let faces: Vec<serde_json::Value> = entry
        .map(|entry| {
            entry
                .faces
                .iter()
                .enumerate()
                .map(|(index, face)| {
                    serde_json::json!({
                        "index": index,
                        "x": face.x,
                        "y": face.y,
                        "width": face.width,
                        "height": face.height,
                        "score": face.score,
                        "person": face.person,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(serde_json::json!({ "people": people, "faces": faces })))
}

/// Recorte cuadrado de una cara, cacheado como WebP.
async fn face_avatar(
    State(state): State<AppState>,
    Query(query): Query<FaceAvatarQuery>,
) -> ApiResult<Response> {
    const AVATAR_SIZE: u32 = 160;
    let path = parse_clean_path(&query.path)?;
    authorize_existing_photo(&state, &path).await?;
    let (face, mtime) = {
        let store = state.faces.read().await;
        let entry = store.entry(&path).ok_or_else(|| {
            ApiError::not_found("La foto aún no tiene rostros analizados")
        })?;
        let face = entry.faces.get(query.index).cloned().ok_or_else(|| {
            ApiError::not_found("La cara ya no existe")
        })?;
        (face, entry.mtime)
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    for value in [
        mtime,
        face.x as u64,
        face.y as u64,
        face.width as u64,
        face.height as u64,
        AVATAR_SIZE as u64,
    ] {
        hasher.update(&value.to_le_bytes());
    }
    let cache_dir = state.paths.thumbs_dir().join("faces");
    let cache_path = cache_dir.join(format!("{}.webp", hasher.finalize().to_hex()));
    if !cache_path.is_file() {
        let source = path.clone();
        let cached = cache_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let image = crate::thumbs::decode_image(&source)
                .map_err(|error| error.to_string())?
                .to_rgb8();
            let avatar = crate::face_detect::avatar_crop(
                &image,
                face.x,
                face.y,
                face.width,
                face.height,
                AVATAR_SIZE,
            );
            let mut bytes = Vec::new();
            {
                let mut cursor = std::io::Cursor::new(&mut bytes);
                let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut cursor);
                encoder
                    .encode(
                        avatar.as_raw(),
                        avatar.width(),
                        avatar.height(),
                        image::ExtendedColorType::Rgb8,
                    )
                    .map_err(|error| error.to_string())?;
            }
            fs::create_dir_all(cached.parent().unwrap_or(Path::new(".")))
                .map_err(|error| error.to_string())?;
            let temp = cached.with_extension("webp.tmp");
            fs::write(&temp, &bytes).map_err(|error| error.to_string())?;
            fs::rename(&temp, &cached).map_err(|error| error.to_string())?;
            Ok(())
        })
        .await
        .map_err(|error| ApiError::internal(format!("El avatar se interrumpió: {error}")))?
        .map_err(|error| ApiError::internal(format!("No se pudo generar el avatar: {error}")))?;
    }
    let bytes = fs::read(&cache_path)
        .map_err(|error| ApiError::internal(format!("No se pudo leer el avatar: {error}")))?;
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static("image/webp")),
            (CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400")),
        ],
        bytes,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Búsqueda
// ---------------------------------------------------------------------------

const SEARCH_PHOTO_LIMIT: usize = 40;
const SEARCH_GROUP_LIMIT: usize = 10;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchQuery {
    q: String,
}

/// Busca fotos por nombre y etiquetas, personas, álbumes o carpetas.
async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let needle = query.q.trim().to_lowercase();
    let empty = serde_json::json!({
        "photos": [],
        "tags": [],
        "people": [],
        "albums": [],
        "folders": [],
    });
    if needle.is_empty() {
        return Ok(Json(empty));
    }
    if needle.chars().count() > 200 {
        return Err(ApiError::bad_request("La búsqueda es demasiado larga"));
    }

    let roots = state.visible_roots().await;
    let exclusions = state.scanner.exclusions();
    let include_hidden = state.scanner.include_hidden();
    let paths = tokio::task::spawn_blocking({
        let needle = needle.clone();
        let roots = roots.clone();
        move || {
            let mut found = Vec::new();
            'outer: for root in &roots {
                for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
                    if scanner::is_ignored(&entry, include_hidden)
                        || scanner::is_excluded(&entry, &exclusions)
                    {
                        continue;
                    }
                    if !entry.file_type().is_file() || !scanner::is_supported_media(entry.path())
                    {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains(&needle) {
                        found.push(entry.path().to_path_buf());
                        if found.len() >= SEARCH_PHOTO_LIMIT {
                            break 'outer;
                        }
                    }
                }
            }
            found
        }
    })
    .await
    .map_err(|error| internal("La búsqueda falló", error))?;

    let refs = paths
        .into_iter()
        .map(|path| PhotoRef {
            folder: path
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf(),
            path,
        })
        .collect();
    let photos = state.scanner.photos_for_refs(refs, roots.clone()).await;

    let tags = {
        let marks = state.marks.read().await;
        let mut tags: Vec<String> = marks.known_tags.clone();
        for mark in marks.marks.values() {
            tags.extend(mark.tags.iter().cloned());
        }
        tags.retain(|tag| tag.to_lowercase().contains(&needle));
        let mut seen: HashSet<String> = HashSet::new();
        tags.retain(|tag| seen.insert(tag.to_lowercase()));
        tags.truncate(SEARCH_GROUP_LIMIT);
        tags
    };
    let people = {
        let faces = state.faces.read().await;
        faces
            .person_names()
            .into_iter()
            .filter(|name| name.to_lowercase().contains(&needle))
            .take(SEARCH_GROUP_LIMIT)
            .collect::<Vec<_>>()
    };
    let albums = {
        let albums = state.albums.read().await;
        albums
            .albums
            .iter()
            .filter(|album| album.name.to_lowercase().contains(&needle))
            .take(SEARCH_GROUP_LIMIT)
            .map(|album| serde_json::json!({ "id": album.id, "name": album.name }))
            .collect::<Vec<_>>()
    };
    let folders = roots
        .into_iter()
        .filter(|path| {
            path.to_string_lossy()
                .to_lowercase()
                .contains(&needle)
        })
        .take(SEARCH_GROUP_LIMIT)
        .collect::<Vec<_>>();

    Ok(Json(serde_json::json!({
        "photos": photos,
        "tags": tags,
        "people": people,
        "albums": albums,
        "folders": folders,
    })))
}

// ---------------------------------------------------------------------------
// Marcadores en lote
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchMarkRequest {
    paths: Vec<String>,
    #[serde(default)]
    add_tags: Vec<String>,
    #[serde(default)]
    remove_tags: Vec<String>,
    #[serde(default)]
    rating: Option<u8>,
    #[serde(default)]
    favorite: Option<bool>,
}

const MAX_BATCH_MARKS: usize = 5_000;

/// Aplica etiquetas, estrellas o favorito a varias fotos guardando una sola vez.
async fn batch_marks(
    State(state): State<AppState>,
    Json(request): Json<BatchMarkRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    if request.paths.is_empty() {
        return Err(ApiError::bad_request("No hay fotos seleccionadas"));
    }
    if request.paths.len() > MAX_BATCH_MARKS {
        return Err(ApiError::bad_request(format!(
            "Demasiadas fotos en una sola operación (máximo {MAX_BATCH_MARKS})"
        )));
    }
    if let Some(rating) = request.rating {
        if rating > 5 {
            return Err(ApiError::bad_request(
                "la puntuación debe estar entre 0 y 5 estrellas",
            ));
        }
    }
    let mut paths = Vec::with_capacity(request.paths.len());
    for raw in &request.paths {
        let path = parse_clean_path(raw)?;
        if state.path_hidden(&path).await {
            return Err(ApiError::not_found("La foto no está disponible"));
        }
        paths.push(path);
    }
    let normalize_all = |values: &[String]| -> ApiResult<Vec<String>> {
        values
            .iter()
            .filter(|value| !value.trim().is_empty())
            .map(|value| {
                marks::normalize_tag(value).map_err(|error| ApiError::bad_request(error.to_string()))
            })
            .collect()
    };
    let add_tags = normalize_all(&request.add_tags)?;
    let remove_tags = normalize_all(&request.remove_tags)?;

    let mut guard = state.marks.write().await;
    let mut next = guard.clone();
    let mut updated = serde_json::Map::new();
    for path in paths {
        let mut mark = next.get(&path).cloned().unwrap_or_default();
        if let Some(rating) = request.rating {
            mark.rating = rating;
        }
        if let Some(favorite) = request.favorite {
            mark.favorite = favorite;
        }
        for tag in &add_tags {
            if !mark.tags.iter().any(|item| item.eq_ignore_ascii_case(tag)) {
                mark.tags.push(tag.clone());
            }
        }
        mark.tags
            .retain(|tag| !remove_tags.iter().any(|item| item.eq_ignore_ascii_case(tag)));
        let mark = mark
            .normalized()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        next.set(path.clone(), mark.clone());
        updated.insert(
            path.display().to_string(),
            if mark.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::to_value(&mark).unwrap_or(serde_json::Value::Null)
            },
        );
    }
    next.register_tags(add_tags);
    marks::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar marks.json", error))?;
    let known_tags = next.known_tags.clone();
    *guard = next;
    Ok(Json(serde_json::json!({
        "marks": updated,
        "known_tags": known_tags,
    })))
}

// ---------------------------------------------------------------------------
// Carpetas protegidas con contraseña
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct LockFolderResponse {
    path: PathBuf,
    locked: bool,
}

#[derive(Serialize)]
struct LocksResponse {
    folders: Vec<LockFolderResponse>,
    timeout_minutes: u32,
}

async fn locks_status(state: &AppState) -> LocksResponse {
    let (timeout_minutes, timeout) = {
        let config = state.config.read().await;
        let minutes = config.preferences.lock_timeout_minutes;
        (minutes, std::time::Duration::from_secs(u64::from(minutes) * 60))
    };
    let locks = state.locks.read().await;
    let mut runtime = state
        .lock_runtime
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    runtime.expire(timeout);
    LocksResponse {
        folders: locks
            .protected_folders()
            .into_iter()
            .map(|path| LockFolderResponse {
                locked: !runtime.is_unlocked(&path),
                path,
            })
            .collect(),
        timeout_minutes,
    }
}

async fn list_locks(State(state): State<AppState>) -> Json<LocksResponse> {
    Json(locks_status(&state).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LockRequest {
    path: String,
    password: String,
    #[serde(default)]
    current: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LockPasswordRequest {
    path: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LockActionRequest {
    #[serde(default)]
    path: Option<String>,
}

/// Protege una carpeta con contraseña (o cambia la existente).
async fn set_lock(
    State(state): State<AppState>,
    Json(request): Json<LockRequest>,
) -> ApiResult<Json<LocksResponse>> {
    let path = parse_clean_path(&request.path)?;
    if !path.is_dir() {
        return Err(ApiError::bad_request(format!(
            "La carpeta no existe: {}",
            path.display()
        )));
    }
    let mut guard = state.locks.write().await;
    if guard.is_protected(&path) {
        let current = request.current.as_deref().unwrap_or_default();
        let valid = guard
            .verify(&path, current)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        if !valid {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "La contraseña actual no es correcta",
            ));
        }
    }
    let mut next = guard.clone();
    next.set_password(path.clone(), &request.password)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    locks::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar locks.json", error))?;
    *guard = next;
    drop(guard);
    {
        let mut runtime = state
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        runtime.lock(Some(&path));
    }
    if let Some(watcher) = &state.watcher {
        watcher.sync_roots(&state.visible_roots().await);
    }
    Ok(Json(locks_status(&state).await))
}

/// Quita la protección de una carpeta (requiere su contraseña).
async fn remove_lock(
    State(state): State<AppState>,
    Json(request): Json<LockPasswordRequest>,
) -> ApiResult<Json<LocksResponse>> {
    let path = parse_clean_path(&request.path)?;
    let mut guard = state.locks.write().await;
    if !guard.is_protected(&path) {
        return Err(ApiError::not_found("La carpeta no está protegida"));
    }
    let valid = guard
        .verify(&path, &request.password)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if !valid {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Contraseña incorrecta",
        ));
    }
    let mut next = guard.clone();
    next.remove(&path);
    locks::save(&state.paths, &next)
        .map_err(|error| internal("No se pudo guardar locks.json", error))?;
    *guard = next;
    drop(guard);
    {
        let mut runtime = state
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        runtime.lock(Some(&path));
    }
    Ok(Json(locks_status(&state).await))
}

/// Desbloquea una carpeta durante la sesión (hasta el auto-bloqueo).
async fn unlock_folder(
    State(state): State<AppState>,
    Json(request): Json<LockPasswordRequest>,
) -> ApiResult<Json<LocksResponse>> {
    let path = parse_clean_path(&request.path)?;
    {
        let locks = state.locks.read().await;
        if !locks.is_protected(&path) {
            return Err(ApiError::not_found("La carpeta no está protegida"));
        }
        let valid = locks
            .verify(&path, &request.password)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        if !valid {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "Contraseña incorrecta",
            ));
        }
    }
    {
        let mut runtime = state
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        runtime.unlock(path.clone());
    }
    if let Some(watcher) = &state.watcher {
        watcher.sync_roots(&state.visible_roots().await);
    }
    Ok(Json(locks_status(&state).await))
}

/// Vuelve a bloquear una carpeta o todas (`path` vacío).
async fn lock_folders(
    State(state): State<AppState>,
    Json(request): Json<LockActionRequest>,
) -> ApiResult<Json<LocksResponse>> {
    let path = match request.path.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(parse_clean_path(value)?),
        _ => None,
    };
    {
        let mut runtime = state
            .lock_runtime
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        runtime.lock(path.as_deref());
    }
    if let Some(watcher) = &state.watcher {
        watcher.sync_roots(&state.visible_roots().await);
    }
    Ok(Json(locks_status(&state).await))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

async fn api_not_found() -> ApiError {
    ApiError::not_found("Endpoint de la API no encontrado")
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/bootstrap", get(bootstrap))
        .route("/config", get(get_config))
        .route("/config/default-view", axum::routing::put(set_default_view))
        .route("/config/view-mode", axum::routing::put(set_view_mode))
        .route("/config/preferences", axum::routing::put(set_preferences))
        .route(
            "/folders",
            get(list_folders).post(add_folder).delete(remove_folder),
        )
        .route("/folders/pick", post(add_folder_pick))
        .route("/photos", get(list_photos))
        .route("/tree", get(folder_tree))
        .route("/photo", get(serve_photo))
        .route("/photo/orientation", post(rotate_photo))
        .route("/photo/edit", post(edit_photo))
        .route("/video/edit", post(edit_video))
        .route("/video/prepare", post(prepare_video))
        .route("/video/prepared/{name}", get(serve_prepared_video))
        .route("/thumb", get(serve_thumb))
        .route("/folder-covers", post(folder_covers))
        .route("/events", get(library_events))
        .route("/albums", get(list_albums).post(create_album))
        .route(
            "/albums/{id}",
            axum::routing::patch(rename_album).delete(delete_album),
        )
        .route("/albums/{id}/photos", get(get_album_photos))
        .route("/albums/{id}/cover", axum::routing::put(set_album_cover))
        .route(
            "/albums/{id}/items",
            post(add_album_items).delete(remove_album_items),
        )
        .route("/marks", get(list_marks).put(set_mark))
        .route("/marks/batch", post(batch_marks))
        .route("/search", get(search))
        .route("/favorites", get(list_favorites))
        .route(
            "/tags",
            get(list_tags)
                .put(create_tag)
                .patch(rename_tag)
                .delete(delete_tag),
        )
        .route("/tags/photos", get(tag_photos))
        .route("/faces", get(list_faces))
        .route("/faces/photos", get(face_photos))
        .route(
            "/faces/person",
            axum::routing::put(rename_person).delete(delete_person),
        )
        .route(
            "/faces/person/cover",
            axum::routing::put(set_person_cover).delete(clear_person_cover),
        )
        .route(
            "/faces/person/photo",
            axum::routing::delete(remove_person_photo),
        )
        .route("/faces/person/faces", get(person_faces))
        .route("/faces/face", axum::routing::put(name_face))
        .route("/faces/cluster", axum::routing::put(name_cluster))
        .route("/faces/group", axum::routing::delete(delete_group))
        .route(
            "/faces/cluster/photos",
            axum::routing::put(assign_cluster_photos),
        )
        .route("/faces/detect", post(detect_faces).delete(cancel_detection))
        .route("/faces/photo", get(photo_faces))
        .route("/face/avatar", get(face_avatar))
        .route(
            "/locks",
            get(list_locks).put(set_lock).delete(remove_lock),
        )
        .route("/locks/unlock", post(unlock_folder))
        .route("/locks/lock", post(lock_folders))
        .route("/trash", post(trash_photos))
        .route("/backup/export", get(export_backup))
        .route("/backup/save", post(save_backup))
        .route("/backup/restore", post(restore_backup_json))
        .route("/backup/restore-file", post(restore_backup_file))
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(MAX_BACKUP_BYTES as usize))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_range_variants() {
        assert!(matches!(
            parse_range("bytes=0-99", 200),
            ParsedRange::Partial(0, 99)
        ));
        assert!(matches!(
            parse_range("bytes=100-", 200),
            ParsedRange::Partial(100, 199)
        ));
        assert!(matches!(
            parse_range("bytes=-50", 200),
            ParsedRange::Partial(150, 199)
        ));
        assert!(matches!(
            parse_range("bytes=500-", 200),
            ParsedRange::Unsatisfiable
        ));
        assert!(matches!(
            parse_range("bytes=99-10", 200),
            ParsedRange::Unsatisfiable
        ));
        assert!(matches!(
            parse_range("bytes=0-999", 200),
            ParsedRange::Partial(0, 199)
        ));
        assert!(matches!(
            parse_range("bytes=0-0", 1),
            ParsedRange::Partial(0, 0)
        ));
        assert!(matches!(
            parse_range("bytes=0-", 0),
            ParsedRange::Unsatisfiable
        ));
        assert!(matches!(parse_range("nonsense", 200), ParsedRange::Full));
        assert!(matches!(
            parse_range("bytes=0-99, 200-299", 400),
            ParsedRange::Partial(0, 99)
        ));
    }

    #[test]
    fn album_summary_previews_only_available_items() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_path_buf();
        let present = folder.join("presente.jpg");
        std::fs::write(&present, b"x").unwrap();
        let missing = folder.join("perdida.jpg");
        let stamp = "2026-01-01T00:00:00Z".to_string();
        let album = albums::Album {
            id: "album-1".to_string(),
            name: "Viajes".to_string(),
            created_at: stamp.clone(),
            updated_at: stamp.clone(),
            items: vec![
                albums::AlbumItem {
                    path: missing,
                    folder: folder.clone(),
                    added_at: stamp.clone(),
                },
                albums::AlbumItem {
                    path: present.clone(),
                    folder,
                    added_at: stamp,
                },
            ],
            cover: None,
        };
        let summary = summarize_album(&album, &[]);
        assert_eq!(summary.item_count, 2);
        assert_eq!(summary.available_count, 1);
        assert_eq!(summary.missing_count, 1);
        assert_eq!(summary.cover_path.as_deref(), Some(present.as_path()));
        assert_eq!(summary.previews.len(), 1);
        assert_eq!(summary.previews[0].path, present);
        assert!(summary.previews[0].modified_ms > 0);
    }

    #[test]
    fn folder_covered_accepts_roots_and_subfolders() {
        let roots = vec![PathBuf::from("/a")];
        assert!(folder_covered(Path::new("/a"), &roots));
        assert!(folder_covered(Path::new("/a/b"), &roots));
        assert!(folder_covered(Path::new("/a/b/c"), &roots));
        assert!(!folder_covered(Path::new("/b"), &roots));
        assert!(!folder_covered(Path::new("/ab"), &roots));
    }
}
