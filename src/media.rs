//! Metadatos y póster de vídeos mediante `ffprobe`/`ffmpeg`.
//!
//! La aplicación no enlaza ninguna biblioteca multimedia: si las herramientas
//! del sistema están disponibles se usan para leer dimensiones, duración y un
//! fotograma de portada. Si no lo están, el vídeo sigue apareciendo en la
//! biblioteca con una portada de reserva y sin duración.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

/// Directorio donde se empaquetan `ffmpeg` y `ffprobe` (AppImage o
/// `vendor/ffmpeg`). Se resuelve con `VISOR_FOTOS_FFMPEG_DIR` y, si no está
/// definida, junto al ejecutable (`../share/visor_fotos/ffmpeg`).
pub fn bundled_tools_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VISOR_FOTOS_FFMPEG_DIR") {
        let path = PathBuf::from(dir);
        if path.is_dir() {
            return Some(path);
        }
    }
    let executable = std::env::current_exe().ok()?;
    let candidate = executable.parent()?.join("../share/visor_fotos/ffmpeg");
    candidate.is_dir().then_some(candidate)
}

/// Ruta del programa indicado: la versión empaquetada si existe y, si no,
/// el nombre para que se busque en `PATH` (herramientas del sistema).
pub fn tool_program(name: &str) -> OsString {
    if let Some(dir) = bundled_tools_dir() {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate.into_os_string();
        }
    }
    OsString::from(name)
}

/// `ffmpeg` empaquetado o del sistema.
pub fn ffmpeg_program() -> PathBuf {
    PathBuf::from(tool_program("ffmpeg"))
}

/// `ffprobe` empaquetado o del sistema.
pub fn ffprobe_program() -> PathBuf {
    PathBuf::from(tool_program("ffprobe"))
}

/// `true` si el programa indicado existe y responde a `-version`.
pub fn tool_available(name: &str) -> bool {
    Command::new(tool_program(name))
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Información básica de una pista de vídeo.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoMeta {
    /// Anchura ya orientada según la matriz de rotación.
    pub width: u32,
    /// Altura ya orientada según la matriz de rotación.
    pub height: u32,
    /// Duración en milisegundos, si `ffprobe` la conoce.
    pub duration_ms: Option<i64>,
    /// Códec de la pista de vídeo (por ejemplo `h264`) y de audio (`aac`).
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    format: Option<ProbeFormat>,
}

#[derive(Deserialize)]
struct ProbeStream {
    codec_name: Option<String>,
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(default)]
    side_data_list: Vec<ProbeSideData>,
    #[serde(default)]
    tags: ProbeTags,
}

#[derive(Deserialize)]
struct ProbeSideData {
    rotation: Option<f64>,
}

#[derive(Deserialize, Default)]
struct ProbeTags {
    rotate: Option<String>,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

/// Ejecuta `ffprobe` sobre el archivo y devuelve sus metadatos.
///
/// Nunca falla de forma ruidosa: si la herramienta no existe, el archivo no es
/// legible o la salida no se entiende, devuelve `None`.
pub fn probe_video(path: &Path) -> Option<VideoMeta> {
    let output = Command::new(ffprobe_program())
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=width,height,codec_name,codec_type:stream_tags=rotate:stream_side_data=rotation:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .ok()?;

    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }

    let parsed: ProbeOutput = serde_json::from_slice(&output.stdout).ok()?;
    let stream = parsed
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("video") || stream.width.is_some())?;
    let video_codec = stream.codec_name.clone();
    let audio_codec = parsed
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("audio"))
        .and_then(|stream| stream.codec_name.clone());

    let mut width = stream.width.unwrap_or(0);
    let mut height = stream.height.unwrap_or(0);

    let rotation = stream
        .side_data_list
        .iter()
        .find_map(|side| side.rotation)
        .or_else(|| {
            stream
                .tags
                .rotate
                .as_deref()
                .and_then(|value| value.trim().parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    if (rotation.round() as i64).rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
    }

    let duration_ms = parsed
        .format
        .and_then(|format| format.duration)
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| (seconds * 1000.0).round() as i64);

    if width == 0 || height == 0 {
        return Some(VideoMeta {
            width: 0,
            height: 0,
            duration_ms,
            video_codec,
            audio_codec,
        });
    }

    Some(VideoMeta {
        width,
        height,
        duration_ms,
        video_codec,
        audio_codec,
    })
}

/// Extrae un fotograma del vídeo como PNG ya escalado a `height` píxeles.
///
/// Prueba primero en el segundo 1 (evita portadas negras) y, si el vídeo es
/// más corto, en el primer fotograma.
pub fn poster_frame(path: &Path, height: u32) -> Option<Vec<u8>> {
    let height = height.clamp(64, 1080);
    for seek in ["1", "0"] {
        let output = Command::new(ffmpeg_program())
            .args(["-v", "error", "-nostdin", "-ss", seek, "-i"])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-an",
                "-vf",
                &format!("scale=-2:{height}"),
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "-",
            ])
            .output()
            .ok()?;

        if output.status.success() && !output.stdout.is_empty() {
            return Some(output.stdout);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tools_or_files_do_not_panic() {
        let result = probe_video(Path::new("/ruta/que/no/existe.mp4"));
        assert!(result.is_none());
        assert!(poster_frame(Path::new("/ruta/que/no/existe.mp4"), 320).is_none());
    }
}
