//! Edición básica de fotos: recorte, giro, volteo y ajustes de color.
//!
//! Los píxeles se procesan en el servidor a resolución completa con la crate
//! `image`; el frontend solo envía las operaciones elegidas. El archivo se
//! escribe en un temporal junto al original y se sustituye de forma atómica.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::orientation;
use crate::storage;
use crate::thumbs;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CropRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl CropRect {
    pub fn sanitize(self) -> Result<Self, String> {
        let values = [self.x, self.y, self.width, self.height];
        if values.iter().any(|value| !value.is_finite()) {
            return Err("El recorte contiene valores no válidos.".to_string());
        }
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let width = self.width.clamp(0.0, 1.0 - x);
        let height = self.height.clamp(0.0, 1.0 - y);
        if width < 0.02 || height < 0.02 {
            return Err("El recorte es demasiado pequeño.".to_string());
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhotoEdit {
    #[serde(default)]
    pub crop: Option<CropRect>,
    #[serde(default)]
    pub quarter_turns: i32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default = "one")]
    pub brightness: f64,
    #[serde(default = "one")]
    pub contrast: f64,
    #[serde(default = "one")]
    pub saturation: f64,
}

fn one() -> f64 {
    1.0
}

impl Default for PhotoEdit {
    fn default() -> Self {
        Self {
            crop: None,
            quarter_turns: 0,
            flip_h: false,
            flip_v: false,
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
        }
    }
}

impl PhotoEdit {
    pub fn validate(&self) -> Result<Self, String> {
        if !self.brightness.is_finite() || !(0.25..=2.0).contains(&self.brightness) {
            return Err("El brillo debe estar entre 0,25 y 2,0.".to_string());
        }
        if !self.contrast.is_finite() || !(0.25..=2.0).contains(&self.contrast) {
            return Err("El contraste debe estar entre 0,25 y 2,0.".to_string());
        }
        if !self.saturation.is_finite() || !(0.0..=2.0).contains(&self.saturation) {
            return Err("La saturación debe estar entre 0 y 2.".to_string());
        }
        let crop = match self.crop {
            Some(rect) => Some(rect.sanitize()?),
            None => None,
        };
        let crop = crop.filter(|rect| {
            !(rect.x.abs() < 1e-6
                && rect.y.abs() < 1e-6
                && (rect.width - 1.0).abs() < 1e-6
                && (rect.height - 1.0).abs() < 1e-6)
        });
        Ok(Self {
            crop,
            quarter_turns: self.quarter_turns.rem_euclid(4),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            brightness: self.brightness,
            contrast: self.contrast,
            saturation: self.saturation,
        })
    }

    pub fn is_identity(&self) -> bool {
        self.crop.is_none()
            && self.quarter_turns == 0
            && !self.flip_h
            && !self.flip_v
            && (self.brightness - 1.0).abs() < 1e-6
            && (self.contrast - 1.0).abs() < 1e-6
            && (self.saturation - 1.0).abs() < 1e-6
    }
}

pub fn supports_format(format: &str) -> bool {
    matches!(
        format,
        "jpg" | "jpeg" | "jfif" | "png" | "webp" | "tif" | "tiff"
    )
}

fn image_format(format: &str) -> Option<ImageFormat> {
    match format {
        "jpg" | "jpeg" | "jfif" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "webp" => Some(ImageFormat::WebP),
        "tif" | "tiff" => Some(ImageFormat::Tiff),
        _ => None,
    }
}

/// Aplica las operaciones en el mismo orden que la vista previa del frontend:
/// orientación EXIF, giro, volteo, recorte y ajustes de color.
pub fn apply(source: &Path, edit: &PhotoEdit) -> Result<DynamicImage, String> {
    let edit = edit.validate()?;
    let mut image = thumbs::decode_image(source).map_err(|error| format!("{error}"))?;

    match edit.quarter_turns {
        1 => image = image.rotate90(),
        2 => image = image.rotate180(),
        3 => image = image.rotate270(),
        _ => {}
    }
    if edit.flip_h {
        image = image.fliph();
    }
    if edit.flip_v {
        image = image.flipv();
    }

    if let Some(crop) = edit.crop {
        let (width, height) = (image.width(), image.height());
        let x0 = (crop.x * f64::from(width))
            .floor()
            .clamp(0.0, f64::from(width - 1)) as u32;
        let y0 = (crop.y * f64::from(height))
            .floor()
            .clamp(0.0, f64::from(height - 1)) as u32;
        let x1 = ((crop.x + crop.width) * f64::from(width))
            .ceil()
            .clamp(f64::from(x0 + 1), f64::from(width)) as u32;
        let y1 = ((crop.y + crop.height) * f64::from(height))
            .ceil()
            .clamp(f64::from(y0 + 1), f64::from(height)) as u32;
        image = image.crop_imm(x0, y0, x1 - x0, y1 - y0);
    }

    if (edit.brightness - 1.0).abs() >= 1e-6
        || (edit.contrast - 1.0).abs() >= 1e-6
        || (edit.saturation - 1.0).abs() >= 1e-6
    {
        let mut rgba = image.to_rgba8();
        adjust_colors_in_place(&mut rgba, edit.brightness, edit.contrast, edit.saturation);
        image = DynamicImage::ImageRgba8(rgba);
    }
    Ok(image)
}

/// Ajustes básicos de color compartidos con la fórmula de la vista previa.
pub fn adjust_colors_in_place(
    rgba: &mut RgbaImage,
    brightness: f64,
    contrast: f64,
    saturation: f64,
) -> bool {
    let b = brightness as f32;
    let c = contrast as f32;
    let s = saturation as f32;
    if (b - 1.0).abs() < 1e-6 && (c - 1.0).abs() < 1e-6 && (s - 1.0).abs() < 1e-6 {
        return false;
    }
    for pixel in rgba.pixels_mut() {
        let mut rgb = [
            f32::from(pixel[0]) / 255.0,
            f32::from(pixel[1]) / 255.0,
            f32::from(pixel[2]) / 255.0,
        ];
        for channel in &mut rgb {
            let mut value = *channel * b;
            value = (value - 0.5) * c + 0.5;
            *channel = value;
        }
        let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        for channel in &mut rgb {
            *channel = luma + (*channel - luma) * s;
        }
        for index in 0..3 {
            pixel[index] = (rgb[index].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    true
}

fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "foto".to_string());
    let unique = format!(
        ".{name}.visor-edit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default()
    );
    path.with_file_name(unique)
}

fn encode(
    image: &DynamicImage,
    file: &mut File,
    format: ImageFormat,
    jpeg_quality: u8,
) -> Result<(), String> {
    match format {
        ImageFormat::Jpeg => {
            let rgb = image.to_rgb8();
            let mut writer = BufWriter::new(file);
            JpegEncoder::new_with_quality(&mut writer, jpeg_quality.clamp(50, 100))
                .encode_image(&rgb)
                .map_err(|error| format!("No se pudo codificar el JPEG: {error}"))?;
            writer
                .flush()
                .map_err(|error| format!("No se pudo escribir la foto: {error}"))?;
        }
        other => {
            image
                .write_to(&mut *file, other)
                .map_err(|error| format!("No se pudo codificar la foto: {error}"))?;
            file.flush()
                .map_err(|error| format!("No se pudo escribir la foto: {error}"))?;
        }
    }
    Ok(())
}

/// Aplica la edición y sustituye el archivo original de forma atómica.
///
/// Con `backup` se conserva una copia del original junto al archivo
/// (`.nombre.visor-bak`) antes de reemplazarlo.
pub fn save(
    source: &Path,
    edit: &PhotoEdit,
    format: &str,
    taken_at: Option<i64>,
    backup: bool,
    jpeg_quality: u8,
) -> Result<Option<PathBuf>, String> {
    let edit = edit.validate()?;
    if edit.is_identity() {
        return Err("No hay cambios que guardar.".to_string());
    }
    let target_format =
        image_format(format).ok_or_else(|| "Este formato no se puede editar.".to_string())?;
    let image = apply(source, &edit)?;
    let temp = temp_sibling(source);
    let result = (|| -> Result<Option<PathBuf>, String> {
        {
            let mut file = File::create(&temp)
                .map_err(|error| format!("No se pudo crear el archivo temporal: {error}"))?;
            encode(&image, &mut file, target_format, jpeg_quality)?;
            file.sync_all()
                .map_err(|error| format!("No se pudo sincronizar la foto: {error}"))?;
        }
        // Tras recodificar se conserva la fecha de captura y la orientación
        // normalizada (1) en el EXIF. En TIFF la orientación 1 es implícita.
        // Tras recodificar se conserva la fecha de captura (EXIF) o, si no
        // hay, la de modificación original: la foto no cambia de posición.
        let original_metadata = fs::metadata(source)
            .map_err(|error| format!("No se pudo leer el archivo original: {error}"))?;
        let original_modified = original_metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX));
        orientation::write_metadata(&temp, 1, taken_at.or(original_modified))?;
        let permissions = original_metadata.permissions();
        fs::set_permissions(&temp, permissions)
            .map_err(|error| format!("No se pudieron conservar los permisos: {error}"))?;
        let backup_path = if backup {
            storage::backup_sibling(source)
                .map_err(|error| format!("No se pudo guardar la copia de seguridad: {error}"))?
        } else {
            None
        };
        fs::rename(&temp, source)
            .map_err(|error| format!("No se pudo reemplazar la foto: {error}"))?;
        Ok(backup_path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Rgb, RgbImage};

    fn write_image(path: &Path) {
        RgbImage::from_fn(40, 20, |x, y| Rgb([(x * 6) as u8, (y * 12) as u8, 100]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn rotates_then_crops_like_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        let edit = PhotoEdit {
            quarter_turns: 1,
            crop: Some(CropRect {
                x: 0.25,
                y: 0.0,
                width: 0.5,
                height: 1.0,
            }),
            ..Default::default()
        };
        let image = apply(&path, &edit).unwrap();
        // 40x20 girada -> 20x40 y recortada a la mitad -> 10x40.
        assert_eq!((image.width(), image.height()), (10, 40));
    }

    #[test]
    fn brightness_changes_pixels_and_reset_is_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        let original = apply(&path, &PhotoEdit::default()).unwrap().to_rgb8();
        let brighter = apply(
            &path,
            &PhotoEdit {
                brightness: 1.5,
                ..Default::default()
            },
        )
        .unwrap()
        .to_rgb8();
        assert!(brighter.as_raw()[0] >= original.as_raw()[0]);
        assert_ne!(brighter.as_raw(), original.as_raw());
        assert!(PhotoEdit::default().is_identity());
    }

    #[test]
    fn save_replaces_original_and_preserves_permissions_and_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let edit = PhotoEdit {
            quarter_turns: 2,
            ..Default::default()
        };
        save(&path, &edit, "png", Some(1_600_000_000), false, 92).unwrap();

        let metadata = fs::metadata(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        }
        let modified = metadata.modified().unwrap();
        assert_eq!(
            modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            1_600_000_000
        );
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("visor-edit"))
            .collect();
        assert!(leftovers.is_empty());
        assert_eq!(
            apply(&path, &PhotoEdit::default()).unwrap().dimensions(),
            (40, 20)
        );
    }

    #[test]
    fn modification_date_is_preserved_without_exif_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
        drop(file);

        let edit = PhotoEdit {
            quarter_turns: 1,
            ..Default::default()
        };
        save(&path, &edit, "png", None, false, 92).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            1_500_000_000
        );
    }

    #[test]
    fn backup_is_kept_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        let original = fs::read(&path).unwrap();
        let edit = PhotoEdit {
            quarter_turns: 1,
            ..Default::default()
        };
        let backup = save(&path, &edit, "png", None, true, 92).unwrap().unwrap();
        assert_eq!(backup, dir.path().join(".foto.png.visor-bak"));
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_ne!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn jpeg_quality_changes_the_output_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.jpg");
        RgbImage::from_fn(80, 60, |x, y| Rgb([(x * 3) as u8, (y * 4) as u8, 120]))
            .save(&path)
            .unwrap();
        let low = dir.path().join("baja.jpg");
        let high = dir.path().join("alta.jpg");
        fs::copy(&path, &low).unwrap();
        fs::copy(&path, &high).unwrap();
        let edit = PhotoEdit {
            quarter_turns: 1,
            ..Default::default()
        };
        save(&low, &edit, "jpg", None, false, 50).unwrap();
        save(&high, &edit, "jpg", None, false, 100).unwrap();
        assert!(
            fs::metadata(&high).unwrap().len() > fs::metadata(&low).unwrap().len(),
            "la calidad 100 debe ocupar más que la 50"
        );
    }

    #[test]
    fn rejects_identity_and_unsupported_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        write_image(&path);
        assert!(save(&path, &PhotoEdit::default(), "png", None, false, 92).is_err());
        let invalid = PhotoEdit {
            brightness: 9.0,
            ..Default::default()
        };
        assert!(apply(&path, &invalid).is_err());
    }
}
