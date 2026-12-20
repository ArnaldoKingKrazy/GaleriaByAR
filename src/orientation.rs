//! Lectura y escritura de la orientación EXIF en el archivo original.
//!
//! Al girar una foto en el visor solo se modifica la etiqueta `Orientation`
//! del bloque EXIF (o se añade un EXIF mínimo si el archivo no tenía), sin
//! recodificar los píxeles. Así la orientación elegida se conserva al abrir
//! la foto desde cualquier otra aplicación.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::scanner;
use crate::storage;

const ORIENTATION_TAG: u16 = 0x0112;
const MAX_IFD_ENTRIES: usize = 4096;

/// Devuelve la orientación actual normalizada (1..=8).
pub fn current(path: &Path) -> u16 {
    scanner::photo_orientation(path)
}

/// Calcula la orientación resultante al girar 90° la imagen ya mostrada.
pub fn rotate(value: u16, clockwise: bool) -> u16 {
    const CW: [u16; 8] = [6, 7, 8, 5, 2, 3, 4, 1];
    const CCW: [u16; 8] = [8, 5, 6, 7, 4, 1, 2, 3];
    let index = usize::from(value.clamp(1, 8) - 1);
    if clockwise {
        CW[index]
    } else {
        CCW[index]
    }
}

/// Formatos en los que se puede guardar la orientación.
pub fn supports(path: &Path) -> bool {
    matches!(
        scanner::photo_format(path).as_str(),
        "jpg" | "jpeg" | "jfif" | "png" | "webp" | "tif" | "tiff"
    )
}

/// Guarda `orientation` en el EXIF del archivo.
///
/// La fecha de modificación se conserva: girar una foto no debe cambiar su
/// fecha ni su posición en la galería.
pub fn save(path: &Path, orientation: u16) -> Result<(), String> {
    let original_modified = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    let result = save_inner(path, orientation);
    if result.is_ok() {
        if let Some(time) = original_modified {
            if let Ok(file) = OpenOptions::new().write(true).open(path) {
                let _ = file.set_times(fs::FileTimes::new().set_modified(time));
            }
        }
    }
    result
}

fn save_inner(path: &Path, orientation: u16) -> Result<(), String> {
    let orientation = orientation.clamp(1, 8);
    match scanner::photo_format(path).as_str() {
        "jpg" | "jpeg" | "jfif" => save_jpeg(path, orientation),
        "png" => save_png(path, orientation),
        "webp" => save_webp(path, orientation),
        "tif" | "tiff" => save_tiff(path, orientation),
        other => Err(format!(
            "El formato {} no permite guardar la orientación.",
            other.to_uppercase()
        )),
    }
}

/// Metadatos tras recodificar una foto editada: normaliza la orientación (la
/// imagen ya está girada) y conserva la fecha de captura como fecha de
/// modificación del archivo si el formato no admite escribirla en EXIF.
///
/// No es un error que algunos formatos recodificados (por ejemplo WebP sin
/// bloque VP8X) no admitan EXIF: sin EXIF la orientación implícita ya es 1.
pub fn write_metadata(path: &Path, orientation: u16, taken_at: Option<i64>) -> Result<(), String> {
    let _ = save(path, orientation);
    if let Some(seconds) = taken_at.filter(|value| *value > 0) {
        let time = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(u64::try_from(seconds).unwrap_or_default());
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(io_error)?;
        file.set_times(fs::FileTimes::new().set_modified(time))
            .map_err(io_error)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers EXIF/TIFF
// ---------------------------------------------------------------------------

fn read_u16(data: &[u8], offset: usize, little: bool) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(if little {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn read_u32(data: &[u8], offset: usize, little: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(if little {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn push_u16(buffer: &mut Vec<u8>, value: u16, little: bool) {
    if little {
        buffer.extend_from_slice(&value.to_le_bytes());
    } else {
        buffer.extend_from_slice(&value.to_be_bytes());
    }
}

fn push_u32(buffer: &mut Vec<u8>, value: u32, little: bool) {
    if little {
        buffer.extend_from_slice(&value.to_le_bytes());
    } else {
        buffer.extend_from_slice(&value.to_be_bytes());
    }
}

/// Analiza el encabezado TIFF de un bloque EXIF.
///
/// Devuelve el orden de bytes, el desplazamiento de IFD0 y, si ya existe, la
/// posición del valor de la etiqueta `Orientation` (relativa al bloque dado).
fn tiff_info(data: &[u8]) -> Option<(bool, usize, Option<usize>)> {
    let base = if data.starts_with(b"Exif\0\0") { 6 } else { 0 };
    let tiff = data.get(base..)?;
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read_u16(tiff, 2, little)? != 42 {
        return None;
    }
    let ifd0 = read_u32(tiff, 4, little)? as usize;
    let count = read_u16(tiff, ifd0, little)? as usize;
    if count > MAX_IFD_ENTRIES {
        return None;
    }
    let entries = ifd0.checked_add(2)?;
    if entries
        .checked_add(count.checked_mul(12)?)?
        .checked_add(4)?
        > tiff.len()
    {
        return None;
    }
    let mut orientation = None;
    for index in 0..count {
        let entry = entries + index * 12;
        let tag = read_u16(tiff, entry, little)?;
        if tag == ORIENTATION_TAG {
            let kind = read_u16(tiff, entry + 2, little)?;
            let number = read_u32(tiff, entry + 4, little)?;
            if kind == 3 && number >= 1 {
                orientation = Some(base + entry + 8);
            }
            break;
        }
    }
    Some((little, base + ifd0, orientation))
}

/// Posición del valor de orientación dentro del bloque EXIF dado.
fn tiff_orientation_offset(data: &[u8]) -> Option<(bool, usize)> {
    let (little, _, orientation) = tiff_info(data)?;
    orientation.map(|offset| (little, offset))
}

/// Crea un EXIF TIFF mínimo con solo la orientación.
fn minimal_tiff(orientation: u16) -> Vec<u8> {
    let mut tiff = Vec::with_capacity(26);
    tiff.extend_from_slice(b"II");
    push_u16(&mut tiff, 42, true);
    push_u32(&mut tiff, 8, true);
    push_u16(&mut tiff, 1, true);
    push_u16(&mut tiff, ORIENTATION_TAG, true);
    push_u16(&mut tiff, 3, true);
    push_u32(&mut tiff, 1, true);
    push_u16(&mut tiff, orientation, true);
    push_u16(&mut tiff, 0, true);
    push_u32(&mut tiff, 0, true);
    tiff
}

/// Añade una nueva IFD0 al final del bloque TIFF con la orientación.
///
/// Se conserva la IFD0 original (queda como datos sin usar) y se actualiza el
/// desplazamiento del encabezado, de modo que ninguna otra estructura del
/// EXIF cambia de posición y los metadatos existentes siguen siendo válidos.
fn extend_tiff_with_orientation(tiff: &[u8], orientation: u16) -> Option<Vec<u8>> {
    let (little, ifd0, _) = tiff_info(tiff)?;
    let base = if tiff.starts_with(b"Exif\0\0") { 6 } else { 0 };
    let data = tiff.get(base..)?;
    let count = read_u16(data, ifd0 - base, little)? as usize;
    let entries_start = ifd0 - base + 2;
    let entries_end = entries_start + count * 12;
    let next_ifd = read_u32(data, entries_end, little)?;

    let mut extended = tiff.to_vec();
    if extended.len() % 2 == 1 {
        extended.push(0);
    }
    let new_ifd0 = extended.len() - base;

    push_u16(&mut extended, (count + 1) as u16, little);
    extended.extend_from_slice(&data[entries_start..entries_end]);
    push_u16(&mut extended, ORIENTATION_TAG, little);
    push_u16(&mut extended, 3, little);
    push_u32(&mut extended, 1, little);
    push_u16(&mut extended, orientation, little);
    push_u16(&mut extended, 0, little);
    push_u32(&mut extended, next_ifd, little);

    let bytes = if little {
        (new_ifd0 as u32).to_le_bytes()
    } else {
        (new_ifd0 as u32).to_be_bytes()
    };
    extended[base + 4..base + 8].copy_from_slice(&bytes);
    Some(extended)
}

fn patch_orientation(
    path: &Path,
    absolute: u64,
    orientation: u16,
    little: bool,
) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(io_error)?;
    let bytes = if little {
        orientation.to_le_bytes()
    } else {
        orientation.to_be_bytes()
    };
    file.seek(SeekFrom::Start(absolute)).map_err(io_error)?;
    file.write_all(&bytes).map_err(io_error)?;
    file.flush().map_err(io_error)?;
    Ok(())
}

fn io_error(error: io::Error) -> String {
    format!("No se pudo leer o escribir la foto: {error}")
}

fn read_prefix(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let mut file = File::open(path).map_err(io_error)?;
    let mut buffer = Vec::new();
    (&mut file)
        .take(max as u64)
        .read_to_end(&mut buffer)
        .map_err(io_error)?;
    Ok(buffer)
}

fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "foto".to_string());
    let unique = format!(
        ".{name}.visor-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default()
    );
    path.with_file_name(unique)
}

fn atomic_replace(path: &Path, contents: &[u8]) -> Result<(), String> {
    let permissions = fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    storage::atomic_write_bytes(path, contents).map_err(io_error)?;
    if let Some(permissions) = permissions {
        let _ = fs::set_permissions(path, permissions);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------

fn save_jpeg(path: &Path, orientation: u16) -> Result<(), String> {
    let prefix = read_prefix(path, 8 * 1024 * 1024)?;
    if prefix.len() < 2 || prefix[0] != 0xFF || prefix[1] != 0xD8 {
        return Err("El archivo no es un JPEG válido.".to_string());
    }

    let mut index = 2;
    while index + 1 < prefix.len() {
        if prefix[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker_start = index;
        let mut cursor = index + 1;
        while cursor < prefix.len() && prefix[cursor] == 0xFF {
            cursor += 1;
        }
        if cursor >= prefix.len() {
            break;
        }
        let marker = prefix[cursor];
        if marker == 0x00 || marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            index = cursor + 1;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if cursor + 2 >= prefix.len() {
            break;
        }
        let length = u16::from_be_bytes([prefix[cursor + 1], prefix[cursor + 2]]) as usize;
        if length < 2 {
            break;
        }
        let payload_start = cursor + 3;
        let payload_end = payload_start + length - 2;
        if payload_end > prefix.len() {
            break;
        }
        if marker == 0xE1
            && length - 2 >= 6
            && prefix[payload_start..payload_start + 6] == *b"Exif\0\0"
        {
            let tiff = &prefix[payload_start + 6..payload_end];
            if let Some((little, offset)) = tiff_orientation_offset(tiff) {
                return patch_orientation(
                    path,
                    (payload_start + 6 + offset) as u64,
                    orientation,
                    little,
                );
            }
            let extended = extend_tiff_with_orientation(tiff, orientation)
                .ok_or_else(|| "No se pudo ampliar el EXIF de la foto.".to_string())?;
            let segment_length = 2 + 6 + extended.len();
            if segment_length > u16::MAX as usize {
                return Err(
                    "El bloque EXIF es demasiado grande para añadir la orientación.".to_string(),
                );
            }
            let mut segment = Vec::with_capacity(segment_length);
            segment.extend_from_slice(&[0xFF, 0xE1]);
            segment.extend_from_slice(&(segment_length as u16).to_be_bytes());
            segment.extend_from_slice(b"Exif\0\0");
            segment.extend_from_slice(&extended);
            return rewrite_jpeg_segment(
                path,
                marker_start as u64,
                (payload_end - marker_start) as u64,
                &segment,
            );
        }
        index = payload_end;
    }

    let tiff = minimal_tiff(orientation);
    let mut segment = Vec::with_capacity(10 + tiff.len());
    segment.extend_from_slice(&[0xFF, 0xE1]);
    segment.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(&tiff);
    // Si hay APP0 (JFIF) se respeta su posición inicial y el EXIF va después.
    let mut insert_at = 2u64;
    if prefix.len() >= 6 && prefix[2] == 0xFF && prefix[3] == 0xE0 {
        let app0_len = u16::from_be_bytes([prefix[4], prefix[5]]) as u64;
        insert_at = 2 + 2 + app0_len;
    }
    rewrite_jpeg_segment(path, insert_at, 0, &segment)
}

fn rewrite_jpeg_segment(
    path: &Path,
    start: u64,
    old_length: u64,
    new_segment: &[u8],
) -> Result<(), String> {
    let temp = temp_sibling(path);
    let result = (|| -> Result<(), String> {
        let mut input = File::open(path).map_err(io_error)?;
        let mut output = File::create(&temp).map_err(io_error)?;
        let copied = io::copy(&mut (&mut input).take(start), &mut output).map_err(io_error)?;
        if copied != start {
            return Err("La foto cambió mientras se guardaba la orientación.".to_string());
        }
        output.write_all(new_segment).map_err(io_error)?;
        let skipped =
            io::copy(&mut (&mut input).take(old_length), &mut io::sink()).map_err(io_error)?;
        if skipped != old_length {
            return Err("La foto cambió mientras se guardaba la orientación.".to_string());
        }
        io::copy(&mut input, &mut output).map_err(io_error)?;
        output.sync_all().map_err(io_error)?;
        let permissions = fs::metadata(path).map_err(io_error)?.permissions();
        fs::set_permissions(&temp, permissions).map_err(io_error)?;
        fs::rename(&temp, path).map_err(io_error)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

fn crc32_chunk(kind: &[u8], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(12 + data.len());
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    chunk.extend_from_slice(&crc32_chunk(kind, data).to_be_bytes());
    chunk
}

fn save_png(path: &Path, orientation: u16) -> Result<(), String> {
    let data = fs::read(path).map_err(io_error)?;
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("El archivo no es un PNG válido.".to_string());
    }
    let mut index = 8;
    while index + 8 <= data.len() {
        let length = u32::from_be_bytes(data[index..index + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = data[index + 4..index + 8].try_into().unwrap();
        let start = index + 8;
        let end = start + length;
        if end + 4 > data.len() {
            break;
        }
        if &kind == b"eXIf" {
            let chunk = &data[start..end];
            if let Some((little, offset)) = tiff_orientation_offset(chunk) {
                return patch_orientation(path, (start + offset) as u64, orientation, little);
            }
            let extended = extend_tiff_with_orientation(chunk, orientation)
                .ok_or_else(|| "No se pudo ampliar el EXIF del PNG.".to_string())?;
            let mut output = Vec::with_capacity(data.len() + extended.len());
            output.extend_from_slice(&data[..index]);
            output.extend_from_slice(&png_chunk(b"eXIf", &extended));
            output.extend_from_slice(&data[end + 4..]);
            return atomic_replace(path, &output);
        }
        if &kind == b"IDAT" {
            let chunk = png_chunk(b"eXIf", &minimal_tiff(orientation));
            let mut output = Vec::with_capacity(data.len() + chunk.len());
            output.extend_from_slice(&data[..index]);
            output.extend_from_slice(&chunk);
            output.extend_from_slice(&data[index..]);
            return atomic_replace(path, &output);
        }
        index = end + 4;
    }
    Err("El PNG no tiene datos de imagen donde insertar la orientación.".to_string())
}

// ---------------------------------------------------------------------------
// WebP
// ---------------------------------------------------------------------------

fn save_webp(path: &Path, orientation: u16) -> Result<(), String> {
    let data = fs::read(path).map_err(io_error)?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("El archivo no es un WebP válido.".to_string());
    }
    let mut index = 12;
    let mut vp8x: Option<usize> = None;
    while index + 8 <= data.len() {
        let kind: [u8; 4] = data[index..index + 4].try_into().unwrap();
        let size = u32::from_le_bytes(data[index + 4..index + 8].try_into().unwrap()) as usize;
        let start = index + 8;
        let end = start + size;
        if end > data.len() {
            break;
        }
        if &kind == b"VP8X" {
            vp8x = Some(index);
        }
        if &kind == b"EXIF" {
            let chunk = &data[start..end];
            if let Some((little, offset)) = tiff_orientation_offset(chunk) {
                return patch_orientation(path, (start + offset) as u64, orientation, little);
            }
            let extended = extend_tiff_with_orientation(chunk, orientation)
                .ok_or_else(|| "No se pudo ampliar el EXIF del WebP.".to_string())?;
            let padded_old = size + (size & 1);
            let padded_new = extended.len() + (extended.len() & 1);
            let mut output = Vec::with_capacity(data.len() + padded_new - padded_old);
            output.extend_from_slice(&data[..index]);
            output.extend_from_slice(b"EXIF");
            output.extend_from_slice(&(extended.len() as u32).to_le_bytes());
            output.extend_from_slice(&extended);
            if extended.len() % 2 == 1 {
                output.push(0);
            }
            output.extend_from_slice(&data[end + (size & 1)..]);
            let riff_size = (output.len() - 8) as u32;
            output[4..8].copy_from_slice(&riff_size.to_le_bytes());
            return atomic_replace(path, &output);
        }
        index = end + (size & 1);
    }

    let Some(vp8x_start) = vp8x else {
        return Err("El WebP no tiene cabecera extendida (VP8X) donde guardar EXIF.".to_string());
    };
    let tiff = minimal_tiff(orientation);
    let vp8x_end = vp8x_start + 8 + 10;
    let mut output = Vec::with_capacity(data.len() + 8 + tiff.len() + 1);
    output.extend_from_slice(&data[..vp8x_end]);
    output.extend_from_slice(b"EXIF");
    output.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
    output.extend_from_slice(&tiff);
    if tiff.len() % 2 == 1 {
        output.push(0);
    }
    output.extend_from_slice(&data[vp8x_end..]);
    output[vp8x_start + 8] |= 0x08; // Marca de bloque EXIF en VP8X.
    let riff_size = (output.len() - 8) as u32;
    output[4..8].copy_from_slice(&riff_size.to_le_bytes());
    atomic_replace(path, &output)
}

// ---------------------------------------------------------------------------
// TIFF
// ---------------------------------------------------------------------------

fn save_tiff(path: &Path, orientation: u16) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_error)?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header).map_err(io_error)?;
    let little = match &header[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err("El archivo no es un TIFF válido.".to_string()),
    };
    if read_u16(&header, 2, little) != Some(42) {
        return Err("El archivo no es un TIFF válido.".to_string());
    }
    let ifd0 = read_u32(&header, 4, little).ok_or("TIFF sin IFD0")? as u64;
    file.seek(SeekFrom::Start(ifd0)).map_err(io_error)?;
    let mut count_bytes = [0u8; 2];
    file.read_exact(&mut count_bytes).map_err(io_error)?;
    let count = if little {
        u16::from_le_bytes(count_bytes)
    } else {
        u16::from_be_bytes(count_bytes)
    } as usize;
    if count > MAX_IFD_ENTRIES {
        return Err("La IFD0 del TIFF no es válida.".to_string());
    }
    let mut entries = vec![0u8; count * 12];
    file.read_exact(&mut entries).map_err(io_error)?;
    let mut next_ifd = [0u8; 4];
    file.read_exact(&mut next_ifd).map_err(io_error)?;

    for index in 0..count {
        let entry = &entries[index * 12..index * 12 + 12];
        let tag = read_u16(entry, 0, little).unwrap_or(0);
        if tag == ORIENTATION_TAG {
            let absolute = ifd0 + 2 + (index * 12) as u64 + 8;
            drop(file);
            return patch_orientation(path, absolute, orientation, little);
        }
    }

    let file_len = file.metadata().map_err(io_error)?.len();
    let new_ifd0 = if file_len % 2 == 1 {
        file_len + 1
    } else {
        file_len
    };
    let mut appended = Vec::with_capacity(count * 12 + 18);
    if file_len % 2 == 1 {
        appended.push(0);
    }
    push_u16(&mut appended, (count + 1) as u16, little);
    appended.extend_from_slice(&entries);
    push_u16(&mut appended, ORIENTATION_TAG, little);
    push_u16(&mut appended, 3, little);
    push_u32(&mut appended, 1, little);
    push_u16(&mut appended, orientation, little);
    push_u16(&mut appended, 0, little);
    appended.extend_from_slice(&next_ifd);

    file.seek(SeekFrom::End(0)).map_err(io_error)?;
    file.write_all(&appended).map_err(io_error)?;
    file.seek(SeekFrom::Start(4)).map_err(io_error)?;
    let bytes = if little {
        (new_ifd0 as u32).to_le_bytes()
    } else {
        (new_ifd0 as u32).to_be_bytes()
    };
    file.write_all(&bytes).map_err(io_error)?;
    file.flush().map_err(io_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn write_jpeg(path: &Path) {
        RgbImage::from_pixel(32, 20, Rgb([40, 90, 160]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn rotation_cycles_return_to_start() {
        for start in 1..=8u16 {
            let mut value = start;
            for _ in 0..4 {
                value = rotate(value, true);
            }
            assert_eq!(value, start, "giro horario desde {start}");
            let mut value = start;
            for _ in 0..4 {
                value = rotate(value, false);
            }
            assert_eq!(value, start, "giro antihorario desde {start}");
        }
        assert_eq!(rotate(1, true), 6);
        assert_eq!(rotate(6, true), 3);
        assert_eq!(rotate(6, false), 1);
    }

    #[test]
    fn minimal_exif_contains_orientation() {
        let tiff = minimal_tiff(6);
        let (little, offset) = tiff_orientation_offset(&tiff).unwrap();
        assert!(little);
        assert_eq!(read_u16(&tiff, offset, little), Some(6));
    }

    #[test]
    fn jpeg_without_exif_gets_orientation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.jpg");
        write_jpeg(&path);
        assert_eq!(current(&path), 1);
        save(&path, 6).unwrap();
        assert_eq!(current(&path), 6);
        // Segundo giro: se modifica el EXIF existente en su sitio.
        save(&path, 3).unwrap();
        assert_eq!(current(&path), 3);
        // El JPEG sigue siendo decodificable.
        assert!(image::ImageReader::open(&path)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .is_ok());
    }

    #[test]
    fn png_gets_orientation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.png");
        RgbImage::from_pixel(24, 16, Rgb([10, 20, 30]))
            .save(&path)
            .unwrap();
        save(&path, 8).unwrap();
        assert_eq!(current(&path), 8);
        save(&path, 5).unwrap();
        assert_eq!(current(&path), 5);
    }

    #[test]
    fn write_metadata_normalizes_orientation_and_keeps_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editada.jpg");
        write_jpeg(&path);
        save(&path, 6).unwrap();
        write_metadata(&path, 1, Some(1_600_000_000)).unwrap();
        assert_eq!(current(&path), 1);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let seconds = modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(seconds, 1_600_000_000);
    }

    #[test]
    fn tiff_gets_orientation_appended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foto.tiff");
        RgbImage::from_pixel(24, 16, Rgb([10, 20, 30]))
            .save(&path)
            .unwrap();
        save(&path, 7).unwrap();
        assert_eq!(current(&path), 7);
    }
}
