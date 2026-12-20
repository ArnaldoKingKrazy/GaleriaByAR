//! Edición básica de vídeo mediante `ffmpeg`/`ffprobe` del sistema o
//! empaquetados junto al ejecutable.
//!
//! El resultado se escribe en un temporal junto al original y solo se
//! reemplaza al terminar correctamente. El progreso se comunica por un canal
//! para poder mostrarlo en la interfaz y cancelar el proceso si se cierra.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::config::VideoQuality;
use crate::media;
use crate::photo_edit::CropRect;
use crate::storage;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VideoEdit {
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default)]
    pub quarter_turns: i32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub crop: Option<CropRect>,
    #[serde(default)]
    pub mute: bool,
}

impl VideoEdit {
    pub fn validate(&self, duration_ms: i64) -> Result<Self, String> {
        if duration_ms <= 0 {
            return Err("No se pudo leer la duración del vídeo.".to_string());
        }
        let start = self.start_ms.clamp(0, duration_ms - 1);
        let mut end = self.end_ms.clamp(start + 1, duration_ms);
        if self.end_ms <= 0 {
            end = duration_ms;
        }
        if end - start < 100 {
            return Err("El corte debe durar al menos 0,1 segundos.".to_string());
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
            start_ms: start,
            end_ms: end,
            quarter_turns: self.quarter_turns.rem_euclid(4),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            crop,
            mute: self.mute,
        })
    }

    pub fn has_changes(&self, duration_ms: i64) -> bool {
        self.start_ms > 0
            || self.end_ms < duration_ms - 1
            || self.quarter_turns != 0
            || self.flip_h
            || self.flip_v
            || self.crop.is_some()
            || self.mute
    }
}

#[derive(Debug)]
pub enum JobError {
    Cancelled,
    Failed(String),
}

pub fn supports_format(format: &str) -> bool {
    matches!(
        format,
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "ogv" | "ogg"
    )
}

fn temp_sibling(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "video".to_string());
    // Se conserva la extensión: ffmpeg deduce el contenedor de salida de ella.
    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let unique = format!(
        ".{stem}.visor-edit-{}-{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default(),
        if extension.is_empty() {
            String::new()
        } else {
            format!(".{extension}")
        }
    );
    path.with_file_name(unique)
}

struct TempGuard(PathBuf);
impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// Construye la cadena de filtros de vídeo. `width` y `height` son las
/// dimensiones ya orientadas por la matriz de rotación del archivo.
pub fn video_filter(edit: &VideoEdit, width: u32, height: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    // El editor elige el encuadre sobre el vídeo sin girar (la vista previa),
    // así que el recorte se aplica antes del giro y del volteo.
    if let Some(crop) = edit.crop {
        let x = ((crop.x * f64::from(width)).round() as u32).min(width.saturating_sub(2)) & !1;
        let y = ((crop.y * f64::from(height)).round() as u32).min(height.saturating_sub(2)) & !1;
        let max_w = width.saturating_sub(x).max(2);
        let max_h = height.saturating_sub(y).max(2);
        let w = (((crop.width * f64::from(width)).round() as u32).clamp(2, max_w)) & !1;
        let h = (((crop.height * f64::from(height)).round() as u32).clamp(2, max_h)) & !1;
        let w = w.max(2);
        let h = h.max(2);
        parts.push(format!("crop={w}:{h}:{x}:{y}"));
    }
    let turns = edit.quarter_turns.rem_euclid(4);
    match turns {
        1 => parts.push("transpose=1".to_string()),
        2 => {
            parts.push("hflip".to_string());
            parts.push("vflip".to_string());
        }
        3 => parts.push("transpose=2".to_string()),
        _ => {}
    }
    if edit.flip_h {
        parts.push("hflip".to_string());
    }
    if edit.flip_v {
        parts.push("vflip".to_string());
    }

    // H.264 y VP9 con yuv420p necesitan dimensiones pares.
    parts.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string());
    parts.join(",")
}

/// Preset/CRF de H.264 y VP9 para cada nivel de calidad.
fn encoder_settings(
    quality: VideoQuality,
) -> (&'static str, &'static str, &'static str, &'static str) {
    match quality {
        VideoQuality::Fast => ("veryfast", "24", "5", "36"),
        VideoQuality::High => ("slow", "17", "0", "28"),
        VideoQuality::Balanced => ("medium", "20", "2", "32"),
    }
}

/// Opciones de guardado independientes del contenido.
#[derive(Clone, Copy, Debug)]
pub struct EditOptions {
    pub backup: bool,
    pub quality: VideoQuality,
}

fn build_command(
    program: &Path,
    source: &Path,
    temp: &Path,
    format: &str,
    edit: &VideoEdit,
    filter: &str,
    options: EditOptions,
) -> Command {
    let mut command = Command::new(program);
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-y")
        .arg("-ss")
        .arg(format!("{:.3}", edit.start_ms as f64 / 1000.0))
        .arg("-i")
        .arg(source)
        .arg("-t")
        .arg(format!(
            "{:.3}",
            (edit.end_ms - edit.start_ms) as f64 / 1000.0
        ))
        .arg("-map")
        .arg("0:v:0");
    if !edit.mute {
        command.arg("-map").arg("0:a:0?");
    }
    command.arg("-vf").arg(filter);
    if edit.mute {
        command.arg("-an");
    }
    let (x264_preset, x264_crf, vp9_cpu, vp9_crf) = encoder_settings(options.quality);
    match format {
        "ogv" | "ogg" => {
            command
                .arg("-c:v")
                .arg("libtheora")
                .arg("-q:v")
                .arg("6")
                .arg("-pix_fmt")
                .arg("yuv420p");
            if !edit.mute {
                command.arg("-c:a").arg("libvorbis").arg("-q:a").arg("4");
            }
        }
        "avi" => {
            command.arg("-c:v").arg("mpeg4").arg("-q:v").arg("4");
            if !edit.mute {
                command
                    .arg("-c:a")
                    .arg("libmp3lame")
                    .arg("-b:a")
                    .arg("192k");
            }
        }
        "webm" => {
            command
                .arg("-c:v")
                .arg("libvpx-vp9")
                .arg("-crf")
                .arg(vp9_crf)
                .arg("-b:v")
                .arg("0")
                .arg("-row-mt")
                .arg("1")
                .arg("-cpu-used")
                .arg(vp9_cpu)
                .arg("-pix_fmt")
                .arg("yuv420p");
            if !edit.mute {
                command.arg("-c:a").arg("libopus").arg("-b:a").arg("128k");
            }
        }
        _ => {
            command
                .arg("-c:v")
                .arg("libx264")
                .arg("-preset")
                .arg(x264_preset)
                .arg("-crf")
                .arg(x264_crf)
                .arg("-pix_fmt")
                .arg("yuv420p");
            if !edit.mute {
                command.arg("-c:a").arg("aac").arg("-b:a").arg("160k");
            }
            // `+faststart` solo lo entiende el muxer MP4/MOV.
            if matches!(format, "mp4" | "m4v" | "mov") {
                command.arg("-movflags").arg("+faststart");
            }
        }
    }
    command
        .arg("-map_metadata")
        .arg("0")
        .arg("-progress")
        .arg("pipe:1")
        .arg("-nostats")
        .arg(temp);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// Ejecuta la edición y reemplaza `source` solo si `ffmpeg` termina bien.
/// Devuelve el progreso (0..1) por `progress`; si se cierra el canal, mata el
/// proceso y elimina el temporal.
pub async fn run_job(
    source: &Path,
    format: &str,
    edit: &VideoEdit,
    width: u32,
    height: u32,
    options: EditOptions,
    progress: mpsc::Sender<f64>,
) -> Result<Option<PathBuf>, JobError> {
    let program = media::ffmpeg_program();
    let temp = temp_sibling(source);
    let guard = TempGuard(temp.clone());
    let filter = video_filter(edit, width, height);
    let mut command = build_command(&program, source, &temp, format, edit, &filter, options);
    let mut child = command
        .spawn()
        .map_err(|error| JobError::Failed(format!("No se pudo iniciar ffmpeg: {error}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buffer = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut buffer).await;
        }
        buffer
    });

    let total = ((edit.end_ms - edit.start_ms).max(1)) as f64 / 1000.0;
    let mut last_percent = -1.0;
    let mut cancelled = false;
    if let Some(stdout) = stdout {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            let mut send_progress = |value: f64| -> bool {
                let percent = value.clamp(0.0, 1.0);
                if (percent - last_percent).abs() < 0.005 && percent < 1.0 {
                    return true;
                }
                last_percent = percent;
                progress.try_send(percent).is_ok() || !progress.is_closed()
            };
            if let Some(value) = trimmed.strip_prefix("out_time_us=") {
                if let Ok(micros) = value.trim().parse::<f64>() {
                    if !send_progress(micros / 1_000_000.0 / total) {
                        cancelled = true;
                        break;
                    }
                }
            } else if let Some(value) = trimmed.strip_prefix("out_time_ms=") {
                if let Ok(micros) = value.trim().parse::<f64>() {
                    if !send_progress(micros / 1_000_000.0 / total) {
                        cancelled = true;
                        break;
                    }
                }
            } else if trimmed == "progress=end" && !send_progress(1.0) {
                cancelled = true;
                break;
            }
        }
    }
    if cancelled {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = stderr_task.await;
        let _ = guard;
        return Err(JobError::Cancelled);
    }

    let status = child
        .wait()
        .await
        .map_err(|error| JobError::Failed(format!("ffmpeg no terminó correctamente: {error}")))?;
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr);
        let last = message
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("ffmpeg devolvió un error");
        return Err(JobError::Failed(format!(
            "No se pudo guardar el vídeo: {}",
            last.trim().chars().take(300).collect::<String>()
        )));
    }
    if !temp.is_file()
        || std::fs::metadata(&temp)
            .map(|meta| meta.len() == 0)
            .unwrap_or(true)
    {
        return Err(JobError::Failed(
            "ffmpeg no generó el vídeo editado.".to_string(),
        ));
    }
    let source_metadata = std::fs::metadata(source)
        .map_err(|error| JobError::Failed(format!("No se pudo leer el vídeo original: {error}")))?;
    let original_modified = source_metadata.modified().ok();
    let permissions = source_metadata.permissions();
    std::fs::set_permissions(&temp, permissions).map_err(|error| {
        JobError::Failed(format!("No se pudieron conservar los permisos: {error}"))
    })?;
    // La fecha original se conserva para que el vídeo no salte de posición.
    if let Some(time) = original_modified {
        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&temp) {
            let _ = file.set_times(std::fs::FileTimes::new().set_modified(time));
        }
    }
    let backup_path = if options.backup {
        storage::backup_sibling(source).map_err(|error| {
            JobError::Failed(format!("No se pudo guardar la copia de seguridad: {error}"))
        })?
    } else {
        None
    };
    std::fs::rename(&temp, source)
        .map_err(|error| JobError::Failed(format!("No se pudo reemplazar el vídeo: {error}")))?;
    std::mem::forget(guard);
    Ok(backup_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn full_edit() -> VideoEdit {
        VideoEdit {
            start_ms: 0,
            end_ms: 1000,
            quarter_turns: 1,
            flip_h: true,
            flip_v: false,
            crop: Some(CropRect {
                x: 0.1,
                y: 0.1,
                width: 0.5,
                height: 0.5,
            }),
            mute: false,
        }
    }

    #[test]
    fn filter_rotates_flips_and_crops_to_even_sizes() {
        let filter = video_filter(&full_edit(), 640, 480);
        assert!(filter.contains("transpose=1"));
        assert!(filter.contains("hflip"));
        assert!(filter.contains("crop="));
        assert!(filter.ends_with("scale=trunc(iw/2)*2:trunc(ih/2)*2"));
        // El recorte se calcula sobre el vídeo original (640x480).
        assert!(filter.contains("crop=320:240:64:48"), "{filter}");
    }

    #[test]
    fn validates_ranges_and_detects_changes() {
        let edit = VideoEdit {
            start_ms: -5,
            end_ms: 5000,
            ..full_edit()
        };
        let valid = edit.validate(3000).unwrap();
        assert_eq!(valid.start_ms, 0);
        assert_eq!(valid.end_ms, 3000);
        assert_eq!(valid.quarter_turns, 1);
        assert!(valid.has_changes(3000));

        let untouched = VideoEdit {
            start_ms: 0,
            end_ms: 3000,
            quarter_turns: 4,
            ..VideoEdit {
                start_ms: 0,
                end_ms: 0,
                quarter_turns: 0,
                flip_h: false,
                flip_v: false,
                crop: None,
                mute: false,
            }
        };
        assert!(!untouched.validate(3000).unwrap().has_changes(3000));
        assert!(VideoEdit {
            start_ms: 0,
            end_ms: 40,
            ..full_edit()
        }
        .validate(3000)
        .is_err());
    }

    #[test]
    fn quality_selects_encoder_settings() {
        let fast = encoder_settings(VideoQuality::Fast);
        let balanced = encoder_settings(VideoQuality::Balanced);
        let high = encoder_settings(VideoQuality::High);
        assert_eq!(fast.0, "veryfast");
        assert_eq!(balanced.0, "medium");
        assert_eq!(high.0, "slow");
        // Más calidad = CRF menor en ambos códecs.
        assert!(fast.1.parse::<u8>().unwrap() > balanced.1.parse::<u8>().unwrap());
        assert!(balanced.1.parse::<u8>().unwrap() > high.1.parse::<u8>().unwrap());
        assert!(fast.3.parse::<u8>().unwrap() > high.3.parse::<u8>().unwrap());
    }

    #[test]
    fn supported_formats_are_the_editable_containers() {
        for format in ["mp4", "m4v", "mov", "webm", "mkv", "avi", "ogv", "ogg"] {
            assert!(supports_format(format), "{format}");
        }
        for format in ["wmv", "flv", "jpg"] {
            assert!(!supports_format(format), "{format}");
        }
    }

    #[tokio::test]
    async fn edits_other_containers() {
        use crate::media;
        if !media::tool_available("ffmpeg") || !media::tool_available("ffprobe") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.mp4");
        let generated = Command::new(media::ffmpeg_program())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=duration=1:size=64x48:rate=10")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args([
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&base)
            .status()
            .unwrap();
        if !generated.success() {
            return;
        }

        for extension in ["mkv", "avi", "ogv"] {
            let source = dir.path().join(format!("clip.{extension}"));
            std::fs::copy(&base, &source).unwrap();
            let before = media::probe_video(&source).unwrap();
            let edit = VideoEdit {
                start_ms: 100,
                end_ms: 800,
                mute: false,
                quarter_turns: 0,
                flip_h: false,
                flip_v: false,
                crop: None,
            }
            .validate(before.duration_ms.unwrap())
            .unwrap();
            let (tx, mut rx) = mpsc::channel::<f64>(8);
            let drainer = tokio::spawn(async move { while rx.recv().await.is_some() {} });
            let result = run_job(
                &source,
                extension,
                &edit,
                before.width,
                before.height,
                EditOptions {
                    backup: false,
                    quality: VideoQuality::Balanced,
                },
                tx,
            )
            .await;
            drainer.await.unwrap();
            assert!(result.is_ok(), "{extension}: {result:?}");
            let after = media::probe_video(&source).unwrap();
            let duration = after.duration_ms.unwrap();
            assert!(duration > 500 && duration < 1100, "{extension}: {duration}");
        }
    }

    #[tokio::test]
    async fn edits_a_generated_video_end_to_end() {
        use crate::media;
        if !media::tool_available("ffmpeg") || !media::tool_available("ffprobe") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        let generated = Command::new(media::ffmpeg_program())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc=duration=1:size=64x48:rate=10")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args([
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .status()
            .unwrap();
        if !generated.success() {
            return;
        }
        let before = media::probe_video(&source).unwrap();
        let edit = VideoEdit {
            start_ms: 100,
            end_ms: 900,
            ..full_edit()
        }
        .validate(before.duration_ms.unwrap())
        .unwrap();

        let (tx, mut rx) = mpsc::channel::<f64>(8);
        let drainer = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = run_job(
            &source,
            "mp4",
            &edit,
            before.width,
            before.height,
            EditOptions {
                backup: true,
                quality: VideoQuality::Balanced,
            },
            tx,
        )
        .await;
        drainer.await.unwrap();
        let backup = result.unwrap().unwrap();
        assert_eq!(backup, dir.path().join(".clip.mp4.visor-bak"));
        let original = media::probe_video(&backup).unwrap();
        assert_eq!(original.duration_ms, before.duration_ms);

        let after = media::probe_video(&source).unwrap();
        assert_eq!((after.width, after.height), (24, 32));
        let duration = after.duration_ms.unwrap();
        assert!(duration < before.duration_ms.unwrap());
        assert!(duration > 500 && duration < 1100, "duración {duration}");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("visor-edit"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
