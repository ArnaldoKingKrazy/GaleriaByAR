//! Generación y caché en disco de miniaturas WebP.
//!
//! Las miniaturas viven en `$XDG_CACHE_HOME/visor_fotos/thumbs` (o en
//! `~/.cache/visor_fotos/thumbs`). Cada archivo de caché se nombra con un hash
//! de la ruta, tamaño, fecha de modificación y altura solicitada, de modo que
//! un cambio en la foto original invalida la miniatura automáticamente.

use std::fmt;
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageReader, Rgb, RgbImage};

use crate::media;
use crate::scanner;
use crate::storage;

pub const DEFAULT_THUMB_HEIGHT: u32 = 320;
pub const MIN_THUMB_HEIGHT: u32 = 64;
pub const MAX_THUMB_HEIGHT: u32 = 640;
/// Tamaño máximo del lado mayor al convertir formatos que el navegador no
/// puede mostrar directamente (TIFF).
pub const MAX_PREVIEW_DIMENSION: u32 = 2560;
const CACHE_VERSION: &[u8] = b"visor_fotos_thumb_v2";
/// Resultado de la limpieza de la caché de miniaturas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheCleanup {
    pub removed_files: usize,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThumbError {
    NotFound,
    InvalidHeight(u32),
    Decode(String),
    Encode(String),
    Io(String),
}

impl fmt::Display for ThumbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "la foto no existe"),
            Self::InvalidHeight(height) => write!(
                f,
                "altura de miniatura no permitida: {height} (rango {MIN_THUMB_HEIGHT}-{MAX_THUMB_HEIGHT})"
            ),
            Self::Decode(reason) => write!(f, "no se pudo decodificar la imagen: {reason}"),
            Self::Encode(reason) => write!(f, "no se pudo codificar la miniatura WebP: {reason}"),
            Self::Io(reason) => write!(f, "error de disco con la miniatura: {reason}"),
        }
    }
}

impl std::error::Error for ThumbError {}

#[derive(Clone, Debug)]
pub struct ThumbService {
    dir: PathBuf,
}

impl ThumbService {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn validate_height(height: u32) -> Result<u32, ThumbError> {
        if (MIN_THUMB_HEIGHT..=MAX_THUMB_HEIGHT).contains(&height) {
            Ok(height)
        } else {
            Err(ThumbError::InvalidHeight(height))
        }
    }

    /// Devuelve la ruta de la miniatura cacheada, generándola si es necesario.
    /// Es una operación bloqueante: desde Axum debe llamarse con `spawn_blocking`.
    pub fn ensure_thumbnail_blocking(
        &self,
        source: &Path,
        height: u32,
    ) -> Result<PathBuf, ThumbError> {
        let height = Self::validate_height(height)?;
        let metadata = fs::metadata(source).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ThumbError::NotFound
            } else {
                ThumbError::Io(error.to_string())
            }
        })?;
        if !metadata.is_file() {
            return Err(ThumbError::NotFound);
        }

        let cache_path = self.cache_path(source, &metadata, height);
        if cache_path.is_file() {
            return Ok(cache_path);
        }

        let bytes = if scanner::is_supported_video(source) {
            encode_video_thumbnail(source, height)?
        } else {
            encode_thumbnail(source, height)?
        };
        fs::create_dir_all(&self.dir).map_err(|error| ThumbError::Io(error.to_string()))?;
        storage::atomic_write_bytes(&cache_path, &bytes)
            .map_err(|error| ThumbError::Io(error.to_string()))?;
        Ok(cache_path)
    }

    /// Convierte una imagen a JPEG para mostrarla en el visor cuando su
    /// formato original no es compatible con el navegador (por ejemplo TIFF).
    pub fn ensure_preview_blocking(
        &self,
        source: &Path,
        max_dimension: u32,
    ) -> Result<PathBuf, ThumbError> {
        let max_dimension = max_dimension.clamp(256, MAX_PREVIEW_DIMENSION);
        let metadata = fs::metadata(source).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ThumbError::NotFound
            } else {
                ThumbError::Io(error.to_string())
            }
        })?;
        if !metadata.is_file() {
            return Err(ThumbError::NotFound);
        }

        let cache_path = self.preview_path(source, &metadata, max_dimension);
        if cache_path.is_file() {
            return Ok(cache_path);
        }

        let image = decode_image(source)?;
        let resized = if image.width().max(image.height()) > max_dimension {
            image.resize(max_dimension, max_dimension, FilterType::Triangle)
        } else {
            image
        };
        let rgb = resized.to_rgb8();
        let mut bytes = Vec::new();
        let mut cursor = Cursor::new(&mut bytes);
        JpegEncoder::new_with_quality(&mut cursor, 90)
            .encode_image(&rgb)
            .map_err(|error| ThumbError::Encode(error.to_string()))?;
        fs::create_dir_all(&self.dir).map_err(|error| ThumbError::Io(error.to_string()))?;
        storage::atomic_write_bytes(&cache_path, &bytes)
            .map_err(|error| ThumbError::Io(error.to_string()))?;
        Ok(cache_path)
    }

    /// Borra miniaturas antiguas y, si sigue habiendo demasiado, las usadas
    /// hace más tiempo hasta bajar de `max_bytes`. Es bloqueante y tolera
    /// errores de disco: devuelve lo que sí se pudo liberar.
    pub fn cleanup_blocking(&self, max_age_days: u64, max_bytes: u64) -> CacheCleanup {
        let mut report = CacheCleanup::default();
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return report;
        };
        let now = SystemTime::now();
        let max_age = Duration::from_secs(max_age_days.saturating_mul(24 * 60 * 60));
        let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        for entry in read_dir.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
            let accessed = metadata.accessed().unwrap_or(modified);
            entries.push((entry.path(), metadata.len(), accessed.max(modified)));
        }

        // Primero caducidad por uso: una miniatura que ya no se necesita.
        entries.retain(|(path, size, used)| {
            let expired = now
                .duration_since(*used)
                .map(|age| age > max_age)
                .unwrap_or(false);
            if expired && fs::remove_file(path).is_ok() {
                report.removed_files += 1;
                report.freed_bytes += size;
                false
            } else {
                true
            }
        });

        // Después límite de tamaño: se eliminan las menos recientes.
        let mut total: u64 = entries.iter().map(|entry| entry.1).sum();
        if total > max_bytes {
            entries.sort_by_key(|entry| entry.2);
            for (path, size, _) in entries {
                if total <= max_bytes {
                    break;
                }
                if fs::remove_file(&path).is_ok() {
                    total = total.saturating_sub(size);
                    report.removed_files += 1;
                    report.freed_bytes += size;
                }
            }
        }
        report.remaining_bytes = total;
        report
    }

    /// Ruta de una miniatura ya generada, sin decodificar la imagen original.
    /// Devuelve `None` si hay que generarla o si el archivo no existe.
    pub fn cached_thumbnail_path(&self, source: &Path, height: u32) -> Option<PathBuf> {
        let height = Self::validate_height(height).ok()?;
        let metadata = fs::metadata(source).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let cache_path = self.cache_path(source, &metadata, height);
        cache_path.is_file().then_some(cache_path)
    }

    /// Borra las miniaturas cacheadas de una foto (las alturas que usa la
    /// interfaz y la vista previa TIFF). Se usa tras girar la foto en el
    /// sitio, cuando el tamaño y la fecha no cambian.
    pub fn invalidate_source(&self, source: &Path, metadata: &fs::Metadata) {
        for height in [240u32, 320, 480, 640] {
            let _ = fs::remove_file(self.cache_path(source, metadata, height));
        }
        let _ = fs::remove_file(self.preview_path(source, metadata, MAX_PREVIEW_DIMENSION));
    }

    /// Calcula la ruta de caché sin generar el archivo. Útil para diagnóstico y pruebas.
    pub fn cache_path(&self, source: &Path, metadata: &fs::Metadata, height: u32) -> PathBuf {
        self.keyed_path(source, metadata, b"thumb", height, "webp")
    }

    fn preview_path(&self, source: &Path, metadata: &fs::Metadata, max_dimension: u32) -> PathBuf {
        self.keyed_path(source, metadata, b"preview", max_dimension, "jpg")
    }

    fn keyed_path(
        &self,
        source: &Path,
        metadata: &fs::Metadata,
        tag: &[u8],
        size: u32,
        extension: &str,
    ) -> PathBuf {
        let mut hasher = blake3::Hasher::new();
        hasher.update(CACHE_VERSION);
        hasher.update(tag);
        hasher.update(source.as_os_str().as_encoded_bytes());
        hasher.update(&metadata.len().to_le_bytes());
        if let Ok(modified) = metadata.modified() {
            let (secs, nanos) = system_time_parts(modified);
            hasher.update(&secs.to_le_bytes());
            hasher.update(&nanos.to_le_bytes());
        }
        hasher.update(&size.to_le_bytes());
        let key = hasher.finalize().to_hex().to_string();
        self.dir.join(format!("{}.{extension}", &key[..40]))
    }
}

fn system_time_parts(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => (
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
            duration.subsec_nanos(),
        ),
        Err(error) => {
            let duration = error.duration();
            let secs = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
            if duration.subsec_nanos() == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - duration.subsec_nanos())
            }
        }
    }
}

pub(crate) fn decode_image(source: &Path) -> Result<DynamicImage, ThumbError> {
    let reader = ImageReader::open(source)
        .map_err(|error| ThumbError::Decode(error.to_string()))?
        .with_guessed_format()
        .map_err(|error| ThumbError::Decode(error.to_string()))?;

    let mut decoder = reader
        .into_decoder()
        .map_err(|error| ThumbError::Decode(error.to_string()))?;
    // Respeta la orientación EXIF (fotos de móvil giradas, etc.).
    let orientation = decoder
        .orientation()
        .map_err(|error| ThumbError::Decode(error.to_string()))?;
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| ThumbError::Decode(error.to_string()))?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn encode_thumbnail(source: &Path, height: u32) -> Result<Vec<u8>, ThumbError> {
    let image = decode_image(source)?;
    encode_webp(image, height)
}

fn encode_video_thumbnail(source: &Path, height: u32) -> Result<Vec<u8>, ThumbError> {
    if let Some(png) = media::poster_frame(source, height) {
        if let Ok(image) = image::load_from_memory_with_format(&png, image::ImageFormat::Png) {
            return encode_webp(image, height);
        }
    }
    // Sin ffmpeg o sin un fotograma legible: portada de reserva.
    let height = height.clamp(MIN_THUMB_HEIGHT, MAX_THUMB_HEIGHT);
    encode_webp(placeholder_frame(height), height)
}

fn encode_webp(image: DynamicImage, height: u32) -> Result<Vec<u8>, ThumbError> {
    if image.width() == 0 || image.height() == 0 {
        return Err(ThumbError::Decode(
            "la imagen no tiene dimensiones".to_string(),
        ));
    }

    // Altura solicitada sin ampliar imágenes más pequeñas; se conserva la
    // relación de aspecto original.
    let target_height = height.min(image.height()).max(1);
    let target_width = ((u128::from(image.width()) * u128::from(target_height)
        + u128::from(image.height()) / 2)
        / u128::from(image.height()))
    .max(1) as u32;
    let target_width = target_width.min(image.width().max(1));
    let resized = if image.width() == target_width && image.height() == target_height {
        image
    } else {
        image.resize_exact(target_width, target_height, FilterType::Triangle)
    };

    let has_alpha = resized.color().has_alpha();
    let mut bytes = Vec::new();
    let mut cursor = Cursor::new(&mut bytes);
    let encoder = WebPEncoder::new_lossless(&mut cursor);
    if has_alpha {
        let rgba = resized.to_rgba8();
        encoder
            .encode(
                rgba.as_raw(),
                rgba.width(),
                rgba.height(),
                ExtendedColorType::Rgba8,
            )
            .map_err(|error| ThumbError::Encode(error.to_string()))?;
    } else {
        let rgb = resized.to_rgb8();
        encoder
            .encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )
            .map_err(|error| ThumbError::Encode(error.to_string()))?;
    }
    Ok(bytes)
}

/// Portada de reserva 16:9 para vídeos sin fotograma disponible.
fn placeholder_frame(height: u32) -> DynamicImage {
    let height = height.max(2);
    let width = ((height as f32) * 16.0 / 9.0).round().max(2.0) as u32;
    let mut image = RgbImage::from_pixel(width, height, Rgb([24, 27, 36]));
    let cy = height as f32 * 0.5;
    let cx = width as f32 * 0.5;
    let half = height as f32 * 0.14;
    let reach = half * 1.6;
    for y in 0..height {
        let py = y as f32 + 0.5;
        let dy = (py - cy).abs();
        if dy > half {
            continue;
        }
        let right = cx - reach * 0.35 + reach * (1.0 - dy / half);
        let start = ((cx - reach * 0.35).ceil() as i64).max(0) as u32;
        let end = (right.ceil() as i64).clamp(0, i64::from(width)) as u32;
        for x in start..end {
            image.put_pixel(x, y, Rgb([150, 162, 190]));
        }
    }
    DynamicImage::ImageRgb8(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    fn save_rgb(path: &Path, width: u32, height: u32, color: [u8; 3]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        RgbImage::from_fn(width, height, |_, _| Rgb(color))
            .save(path)
            .unwrap();
    }

    fn decode_webp(path: &Path) -> image::DynamicImage {
        ImageReader::open(path)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
    }

    #[test]
    fn generates_scaled_webp_and_reuses_cache() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("foto.png");
        save_rgb(&source, 800, 400, [30, 120, 220]);
        let service = ThumbService::new(dir.path().join("cache/thumbs"));

        let thumb = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        assert!(thumb.exists());
        assert_eq!(thumb.extension().and_then(|e| e.to_str()), Some("webp"));
        assert!(thumb.starts_with(&service.dir));
        let image = decode_webp(&thumb);
        assert_eq!((image.width(), image.height()), (640, 320));

        let mtime_before = fs::metadata(&thumb).unwrap().modified().unwrap();
        let again = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        assert_eq!(thumb, again);
        assert_eq!(
            fs::metadata(&again).unwrap().modified().unwrap(),
            mtime_before
        );
    }

    #[test]
    fn preserves_alpha_and_small_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("alpha.png");
        RgbaImage::from_fn(40, 20, |x, _| {
            Rgba([255, 0, 0, if x < 20 { 255 } else { 0 }])
        })
        .save(&source)
        .unwrap();
        let service = ThumbService::new(dir.path().join("thumbs"));
        let thumb = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        let image = decode_webp(&thumb);
        assert_eq!((image.width(), image.height()), (40, 20));
        assert!(image.color().has_alpha());
    }

    #[test]
    fn change_in_source_produces_new_cache_entry() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("foto.png");
        save_rgb(&source, 800, 400, [1, 2, 3]);
        let service = ThumbService::new(dir.path().join("thumbs"));

        let first = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        save_rgb(&source, 500, 500, [90, 80, 70]);
        let second = service.ensure_thumbnail_blocking(&source, 320).unwrap();

        assert_ne!(first, second);
        let image = decode_webp(&second);
        assert_eq!((image.width(), image.height()), (320, 320));
    }

    #[test]
    fn rejects_missing_files_and_invalid_heights() {
        let dir = tempfile::tempdir().unwrap();
        let service = ThumbService::new(dir.path().join("thumbs"));
        assert_eq!(
            service.ensure_thumbnail_blocking(&dir.path().join("no-existe.jpg"), 320),
            Err(ThumbError::NotFound)
        );

        let source = dir.path().join("foto.png");
        save_rgb(&source, 20, 20, [0, 0, 0]);
        assert_eq!(
            service.ensure_thumbnail_blocking(&source, 10),
            Err(ThumbError::InvalidHeight(10))
        );
        assert_eq!(
            service.ensure_thumbnail_blocking(&source, 5000),
            Err(ThumbError::InvalidHeight(5000))
        );
    }

    #[test]
    fn corrupt_image_returns_decode_error() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("rota.jpg");
        fs::write(&source, b"esto no es una imagen").unwrap();
        let service = ThumbService::new(dir.path().join("thumbs"));
        assert!(matches!(
            service.ensure_thumbnail_blocking(&source, 320),
            Err(ThumbError::Decode(_))
        ));
    }

    #[test]
    fn video_without_usable_stream_gets_placeholder_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        fs::write(&source, b"no es un video real").unwrap();
        let service = ThumbService::new(dir.path().join("thumbs"));

        let thumb = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        let image = decode_webp(&thumb);
        assert_eq!(image.height(), 320);
        let expected_width = (320.0_f64 * 16.0 / 9.0).round() as u32;
        assert_eq!(image.width(), expected_width);
    }

    #[test]
    fn cached_thumbnail_path_only_returns_existing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("foto.png");
        save_rgb(&source, 400, 200, [10, 20, 30]);
        let service = ThumbService::new(dir.path().join("thumbs"));

        assert_eq!(service.cached_thumbnail_path(&source, 320), None);
        let thumb = service.ensure_thumbnail_blocking(&source, 320).unwrap();
        assert_eq!(service.cached_thumbnail_path(&source, 320), Some(thumb));
        assert_eq!(service.cached_thumbnail_path(&source, 10), None);
        assert_eq!(
            service.cached_thumbnail_path(&dir.path().join("no-existe.png"), 320),
            None
        );
    }

    #[test]
    fn cleanup_removes_expired_and_excess_cache_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("thumbs");
        fs::create_dir_all(&cache).unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(100 * 24 * 60 * 60);
        let mut paths = Vec::new();
        for (name, size, mtime) in [
            ("antigua.webp", 100u64, old),
            ("reciente-a.webp", 100, now - Duration::from_secs(3600)),
            ("reciente-b.webp", 100, now - Duration::from_secs(60)),
        ] {
            let path = cache.join(name);
            fs::write(&path, vec![0u8; size as usize]).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_times(fs::FileTimes::new().set_modified(mtime).set_accessed(mtime))
                .unwrap();
            paths.push(path);
        }
        let service = ThumbService::new(cache.clone());

        let report = service.cleanup_blocking(60, 250);
        assert_eq!(report.removed_files, 1);
        assert_eq!(report.freed_bytes, 100);
        assert!(!paths[0].exists());
        assert!(paths[1].exists() && paths[2].exists());

        // Con límite de tamaño se elimina primero la usada hace más tiempo.
        let report = service.cleanup_blocking(60, 150);
        assert_eq!(report.removed_files, 1);
        assert!(!paths[1].exists());
        assert!(paths[2].exists());
        assert_eq!(report.remaining_bytes, 100);
    }

    #[test]
    fn tiff_preview_is_converted_to_bounded_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("escaneo.tif");
        RgbImage::from_fn(600, 300, |x, _| Rgb([(x % 256) as u8, 100, 50]))
            .save(&source)
            .unwrap();
        let service = ThumbService::new(dir.path().join("cache"));

        let preview = service.ensure_preview_blocking(&source, 256).unwrap();
        assert_eq!(preview.extension().and_then(|e| e.to_str()), Some("jpg"));
        let image = ImageReader::open(&preview)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!((image.width(), image.height()), (256, 128));
        assert_eq!(
            service.ensure_preview_blocking(&source, 256).unwrap(),
            preview
        );
    }
}
