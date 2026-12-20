//! Detección de rostros y extracción de embeddings con modelos ONNX.
//!
//! Se ejecuta en Rust puro con `tract`: YuNet localiza las caras y sus cinco
//! puntos de referencia, y SFace calcula un vector de 128 dimensiones sobre la
//! cara alineada. Los modelos se empaquetan con la aplicación.

use std::fmt;
use std::path::Path;

use image::imageops::FilterType;
use image::{DynamicImage, Rgb, RgbImage};
use tract_onnx::prelude::*;

/// Lado de la entrada de YuNet.
pub const DETECT_INPUT: u32 = 640;
/// Lado de la cara alineada para SFace.
pub const EMBEDDING_INPUT: u32 = 112;
/// Confianza mínima de una detección.
pub const SCORE_THRESHOLD: f32 = 0.7;
/// Umbral de solapamiento para descartar cajas duplicadas.
pub const NMS_THRESHOLD: f32 = 0.3;

/// Puntos de referencia de una cara alineada de 112×112 (plantilla ArcFace,
/// la misma que usa SFace).
const ALIGN_TEMPLATE: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

type Runner = Box<dyn Fn(TVec<TValue>) -> TractResult<TVec<TValue>> + Send + Sync>;

#[derive(Debug)]
pub enum FaceEngineError {
    Model(String),
    Inference(String),
}

impl fmt::Display for FaceEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(reason) => write!(f, "no se pudo cargar el modelo de rostros: {reason}"),
            Self::Inference(reason) => write!(f, "falló la inferencia de rostros: {reason}"),
        }
    }
}

impl std::error::Error for FaceEngineError {}

impl From<TractError> for FaceEngineError {
    fn from(error: TractError) -> Self {
        Self::Inference(error.to_string())
    }
}

/// Una cara detectada, con su caja en píxeles de la imagen original.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedFace {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub score: f32,
    pub landmarks: [[f32; 2]; 5],
    pub embedding: Vec<f32>,
}

pub struct FaceEngine {
    detector: Runner,
    recognizer: Runner,
}

impl FaceEngine {
    /// Carga los dos modelos desde el directorio indicado.
    pub fn load(models_dir: &Path) -> Result<Self, FaceEngineError> {
        let detector = compile(&models_dir.join("yunet.onnx"))?;
        let recognizer = compile(&models_dir.join("sface.onnx"))?;
        Ok(Self {
            detector,
            recognizer,
        })
    }

    /// Detecta caras, las alinea y calcula su embedding.
    pub fn analyze(&mut self, image: &DynamicImage) -> Result<Vec<DetectedFace>, FaceEngineError> {
        let rgb = image.to_rgb8();
        let (width, height) = rgb.dimensions();
        if width == 0 || height == 0 {
            return Ok(Vec::new());
        }
        let tensor = detection_tensor(&rgb);
        let outputs = (self.detector)(tvec!(tensor.into()))?;
        let mut faces = decode_detections(&outputs, width, height)?;
        faces = suppress_overlaps(faces);
        for face in &mut faces {
            let aligned = align_face(&rgb, &face.landmarks);
            face.embedding = embed(&mut self.recognizer, &aligned)?;
        }
        Ok(faces)
    }

}

fn compile(path: &Path) -> Result<Runner, FaceEngineError> {
    if !path.is_file() {
        return Err(FaceEngineError::Model(format!(
            "falta el archivo {}",
            path.display()
        )));
    }
    let plan = tract_onnx::onnx()
        .model_for_path(path)
        .map_err(|error| FaceEngineError::Model(error.to_string()))?
        .into_optimized()
        .map_err(|error| FaceEngineError::Model(error.to_string()))?
        .into_runnable()
        .map_err(|error| FaceEngineError::Model(error.to_string()))?;
    Ok(Box::new(move |inputs| plan.run(inputs)))
}

// ---------------------------------------------------------------------------
// Detección (YuNet)
// ---------------------------------------------------------------------------

fn detection_tensor(image: &RgbImage) -> Tensor {
    let resized = image::imageops::resize(image, DETECT_INPUT, DETECT_INPUT, FilterType::Triangle);
    let plane = (DETECT_INPUT * DETECT_INPUT) as usize;
    let mut data = vec![0f32; 3 * plane];
    for (x, y, pixel) in resized.enumerate_pixels() {
        let offset = y as usize * DETECT_INPUT as usize + x as usize;
        // YuNet se entrenó con BGR (como OpenCV); el rojo es el último canal.
        data[offset] = pixel[2] as f32;
        data[plane + offset] = pixel[1] as f32;
        data[2 * plane + offset] = pixel[0] as f32;
    }
    tract_ndarray::Array4::from_shape_vec((1, 3, DETECT_INPUT as usize, DETECT_INPUT as usize), data)
        .expect("la forma del tensor coincide con sus datos")
        .into()
}

fn decode_detections(
    outputs: &[TValue],
    image_width: u32,
    image_height: u32,
) -> Result<Vec<DetectedFace>, FaceEngineError> {
    if outputs.len() != 12 {
        return Err(FaceEngineError::Inference(format!(
            "YuNet devolvió {} salidas en lugar de 12",
            outputs.len()
        )));
    }
    let mut faces = Vec::new();
    let scale_x = image_width as f32 / DETECT_INPUT as f32;
    let scale_y = image_height as f32 / DETECT_INPUT as f32;
    for (level, stride) in [8u32, 16, 32].iter().enumerate() {
        let cls = outputs[level]
            .view()
            .as_slice::<f32>()
            .map_err(|error| FaceEngineError::Inference(error.to_string()))?;
        let obj = outputs[3 + level]
            .view()
            .as_slice::<f32>()
            .map_err(|error| FaceEngineError::Inference(error.to_string()))?;
        let bbox = outputs[6 + level]
            .view()
            .as_slice::<f32>()
            .map_err(|error| FaceEngineError::Inference(error.to_string()))?;
        let kps = outputs[9 + level]
            .view()
            .as_slice::<f32>()
            .map_err(|error| FaceEngineError::Inference(error.to_string()))?;
        let cols = (DETECT_INPUT / stride) as usize;
        let stride = *stride as f32;
        for row in 0..cols {
            for col in 0..cols {
                let index = row * cols + col;
                let score = (cls[index] * obj[index]).max(0.0).sqrt();
                if score < SCORE_THRESHOLD {
                    continue;
                }
                let cx = (col as f32 + bbox[index * 4]) * stride;
                let cy = (row as f32 + bbox[index * 4 + 1]) * stride;
                let w = bbox[index * 4 + 2].exp() * stride;
                let h = bbox[index * 4 + 3].exp() * stride;
                let left = ((cx - w / 2.0) * scale_x).max(0.0);
                let top = ((cy - h / 2.0) * scale_y).max(0.0);
                let right = ((cx + w / 2.0) * scale_x).min(image_width as f32);
                let bottom = ((cy + h / 2.0) * scale_y).min(image_height as f32);
                if right - left < 2.0 || bottom - top < 2.0 {
                    continue;
                }
                let mut landmarks = [[0f32; 2]; 5];
                for (point, landmark) in landmarks.iter_mut().enumerate() {
                    landmark[0] = (kps[index * 10 + point * 2] + col as f32) * stride * scale_x;
                    landmark[1] = (kps[index * 10 + point * 2 + 1] + row as f32) * stride * scale_y;
                }
                faces.push(DetectedFace {
                    x: left.round() as u32,
                    y: top.round() as u32,
                    width: (right - left).round().max(1.0) as u32,
                    height: (bottom - top).round().max(1.0) as u32,
                    score,
                    landmarks,
                    embedding: Vec::new(),
                });
            }
        }
    }
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(faces)
}

fn overlap(a: &DetectedFace, b: &DetectedFace) -> f32 {
    let left = a.x.max(b.x) as f32;
    let top = a.y.max(b.y) as f32;
    let right = (a.x + a.width).min(b.x + b.width) as f32;
    let bottom = (a.y + a.height).min(b.y + b.height) as f32;
    let intersection = (right - left).max(0.0) * (bottom - top).max(0.0);
    let area_a = a.width as f32 * a.height as f32;
    let area_b = b.width as f32 * b.height as f32;
    let union = area_a + area_b - intersection;
    if union <= 0.0 {
        0.0
    } else {
        intersection / union
    }
}

fn suppress_overlaps(candidates: Vec<DetectedFace>) -> Vec<DetectedFace> {
    let mut kept: Vec<DetectedFace> = Vec::new();
    for face in candidates {
        if kept
            .iter()
            .all(|existing| overlap(existing, &face) < NMS_THRESHOLD)
        {
            kept.push(face);
        }
    }
    kept
}

// ---------------------------------------------------------------------------
// Alineación y embedding (SFace)
// ---------------------------------------------------------------------------

/// Transformación de similitud compleja `destino = w * origen + t`.
struct Similarity {
    w: (f32, f32),
    t: (f32, f32),
}

impl Similarity {
    /// Mínimos cuadrados sobre las correspondencias origen → destino.
    fn fit(source: &[[f32; 2]; 5], destination: &[[f32; 2]; 5]) -> Option<Self> {
        let n = source.len() as f32;
        let mut mean_source = (0f32, 0f32);
        let mut mean_destination = (0f32, 0f32);
        for (s, d) in source.iter().zip(destination) {
            mean_source.0 += s[0];
            mean_source.1 += s[1];
            mean_destination.0 += d[0];
            mean_destination.1 += d[1];
        }
        mean_source.0 /= n;
        mean_source.1 /= n;
        mean_destination.0 /= n;
        mean_destination.1 /= n;

        let mut numerator = (0f32, 0f32);
        let mut denominator = 0f32;
        for (s, d) in source.iter().zip(destination) {
            let sx = s[0] - mean_source.0;
            let sy = s[1] - mean_source.1;
            let dx = d[0] - mean_destination.0;
            let dy = d[1] - mean_destination.1;
            // (sx + i sy)* (dx + i dy) = (sx*dx + sy*dy) + i (sx*dy - sy*dx)
            numerator.0 += sx * dx + sy * dy;
            numerator.1 += sx * dy - sy * dx;
            denominator += sx * sx + sy * sy;
        }
        if denominator <= f32::EPSILON {
            return None;
        }
        let w = (numerator.0 / denominator, numerator.1 / denominator);
        // t = destino medio - w * origen medio
        let t = (
            mean_destination.0 - (w.0 * mean_source.0 - w.1 * mean_source.1),
            mean_destination.1 - (w.0 * mean_source.1 + w.1 * mean_source.0),
        );
        Some(Self { w, t })
    }

    /// Aplica la transformación inversa a un punto destino.
    fn inverse_point(&self, x: f32, y: f32) -> (f32, f32) {
        let dx = x - self.t.0;
        let dy = y - self.t.1;
        let norm = self.w.0 * self.w.0 + self.w.1 * self.w.1;
        let inv = (self.w.0 / norm, -self.w.1 / norm);
        (inv.0 * dx - inv.1 * dy, inv.0 * dy + inv.1 * dx)
    }
}

fn sample_bilinear(image: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let (width, height) = image.dimensions();
    let x = x.clamp(0.0, (width - 1) as f32);
    let y = y.clamp(0.0, (height - 1) as f32);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let p00 = image.get_pixel(x0, y0);
    let p10 = image.get_pixel(x1, y0);
    let p01 = image.get_pixel(x0, y1);
    let p11 = image.get_pixel(x1, y1);
    let mut out = [0u8; 3];
    for channel in 0..3 {
        let top = p00[channel] as f32 * (1.0 - fx) + p10[channel] as f32 * fx;
        let bottom = p01[channel] as f32 * (1.0 - fx) + p11[channel] as f32 * fx;
        out[channel] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
    }
    Rgb(out)
}

/// Recorta y alinea la cara a 112×112 con la plantilla de SFace.
pub fn align_face(image: &RgbImage, landmarks: &[[f32; 2]; 5]) -> RgbImage {
    let mut aligned = RgbImage::new(EMBEDDING_INPUT, EMBEDDING_INPUT);
    let Some(transform) = Similarity::fit(landmarks, &ALIGN_TEMPLATE) else {
        return aligned;
    };
    for y in 0..EMBEDDING_INPUT {
        for x in 0..EMBEDDING_INPUT {
            let (sx, sy) = transform.inverse_point(x as f32, y as f32);
            aligned.put_pixel(x, y, sample_bilinear(image, sx, sy));
        }
    }
    aligned
}

fn embed(recognizer: &mut Runner, aligned: &RgbImage) -> Result<Vec<f32>, FaceEngineError> {
    let plane = (EMBEDDING_INPUT * EMBEDDING_INPUT) as usize;
    let mut data = vec![0f32; 3 * plane];
    for (x, y, pixel) in aligned.enumerate_pixels() {
        let offset = y as usize * EMBEDDING_INPUT as usize + x as usize;
        for channel in 0..3 {
            // El modelo ONNX de SFace incluye su propia normalización interna:
            // se le pasa el píxel tal cual (0-255) en orden RGB.
            data[channel * plane + offset] = pixel[channel] as f32;
        }
    }
    let tensor: Tensor =
        tract_ndarray::Array4::from_shape_vec((1, 3, EMBEDDING_INPUT as usize, EMBEDDING_INPUT as usize), data)
            .expect("la forma del tensor coincide con sus datos")
            .into();
    let outputs = recognizer(tvec!(tensor.into()))?;
    let values = outputs[0]
        .view()
        .as_slice::<f32>()
        .map_err(|error| FaceEngineError::Inference(error.to_string()))?;
    let mut embedding: Vec<f32> = values.to_vec();
    let norm = embedding
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut embedding {
            *value /= norm;
        }
    }
    Ok(embedding)
}

/// Recorte cuadrado alrededor de una cara para usarlo como avatar.
pub fn avatar_crop(
    image: &RgbImage,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    size: u32,
) -> RgbImage {
    let side = (width.max(height) as f32 * 1.6).max(8.0);
    let cx = x as f32 + width as f32 / 2.0;
    let cy = y as f32 + height as f32 / 2.0;
    let left = cx - side / 2.0;
    let top = cy - side / 2.0;
    let mut avatar = RgbImage::new(size, size);
    for y in 0..size {
        for x in 0..size {
            let sx = left + (x as f32 / size as f32) * side;
            let sy = top + (y as f32 / size as f32) * side;
            avatar.put_pixel(x, y, sample_bilinear(image, sx, sy));
        }
    }
    avatar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_recovers_known_transform() {
        // destino = 2 * rotación(30°) * origen + (5, -3)
        let angle = 30f32.to_radians();
        let scale = 2.0f32;
        let w = (scale * angle.cos(), scale * angle.sin());
        let t = (5.0f32, -3.0f32);
        let source = [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [10.0, 10.0], [5.0, 5.0]];
        let mut destination = [[0f32; 2]; 5];
        for (dst, src) in destination.iter_mut().zip(&source) {
            dst[0] = w.0 * src[0] - w.1 * src[1] + t.0;
            dst[1] = w.0 * src[1] + w.1 * src[0] + t.1;
        }
        let transform = Similarity::fit(&source, &destination).unwrap();
        assert!((transform.w.0 - w.0).abs() < 1e-4);
        assert!((transform.w.1 - w.1).abs() < 1e-4);
        assert!((transform.t.0 - t.0).abs() < 1e-3);
        assert!((transform.t.1 - t.1).abs() < 1e-3);
        let (x, y) = transform.inverse_point(destination[2][0], destination[2][1]);
        assert!((x - source[2][0]).abs() < 1e-3);
        assert!((y - source[2][1]).abs() < 1e-3);
    }

    #[test]
    fn nms_keeps_the_best_box() {
        let face = |x: u32, y: u32, score: f32| DetectedFace {
            x,
            y,
            width: 20,
            height: 20,
            score,
            landmarks: [[0.0; 2]; 5],
            embedding: Vec::new(),
        };
        let kept = suppress_overlaps(vec![
            face(0, 0, 0.9),
            face(2, 2, 0.8),
            face(100, 100, 0.7),
        ]);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].score, 0.9);
    }
}
