//! Local image export. PDF.js decodes non-JPEG images off the UI thread;
//! this backend preserves compatible JPEG streams and writes files safely.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use lopdf::{Document, Object, Stream};
use parking_lot::Mutex;
use serde::Deserialize;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};

use crate::{core::Core, error::{Error, Result}};

const MAX_PDF: u64 = 256 * 1024 * 1024;
const MAX_RASTER_BYTES: usize = 96 * 1024 * 1024;

struct Export {
    id: u32,
    folder: PathBuf,
    pdf: Document,
}

static NEXT: AtomicU32 = AtomicU32::new(1);
static ACTIVE: Mutex<Option<Arc<Export>>> = Mutex::new(None);

fn read_pdf(path: &Path) -> Result<Document> {
    let file = std::fs::File::open(path)?;
    let too_large = || Error::other("Image extraction currently supports PDFs up to 256 MiB");
    if file.metadata()?.len() > MAX_PDF { return Err(too_large()); }
    let mut bytes = Vec::new();
    file.take(MAX_PDF + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PDF { return Err(too_large()); }
    let pdf = Document::load_mem(&bytes).map_err(|_| Error::other("Could not read the saved PDF for image extraction"))?;
    if pdf.is_encrypted() || pdf.was_encrypted() {
        return Err(Error::other("This PDF is encrypted; images were not extracted"));
    }
    Ok(pdf)
}

#[tauri::command]
pub async fn begin_pdf_image_export(core: tauri::State<'_, Arc<Core>>, id: i64, folder: String) -> Result<u32> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let source = crate::media::dest_for_id(&core, id).ok_or_else(|| Error::other("The saved PDF is no longer on disk"))?;
        let folder = Path::new(&folder).canonicalize()?;
        if !folder.is_dir() { return Err(Error::other("Choose an existing output folder")); }
        let pdf = read_pdf(Path::new(&source))?;
        let mut active = ACTIVE.lock();
        if active.is_some() { return Err(Error::other("Another PDF image export is already running")); }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        *active = Some(Arc::new(Export { id, folder, pdf }));
        Ok(id)
    }).await.map_err(|err| Error::other(err.to_string()))?
}

#[tauri::command]
pub fn end_pdf_image_export(ticket: u32) {
    let mut active = ACTIVE.lock();
    if active.as_ref().is_some_and(|e| e.id == ticket) { active.take(); }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportImage {
    page: u32,
    number: u32,
    width: u32,
    height: u32,
    source_ref: Option<String>,
    raster: Option<Raster>,
}

fn object_id(source_ref: &str) -> Option<(u32, u16)> {
    let (number, generation) = source_ref.split_once('R')?;
    Some((number.parse().ok()?, if generation.is_empty() { 0 } else { generation.parse().ok()? }))
}

// Only return JPEGs that don't depend on the PDF's mask, palette or decode
// settings. The caller writes a lossless PNG from PDF.js for the other cases.
fn original_jpeg(s: &Stream, width: u32, height: u32) -> Option<&[u8]> {
    let dict = &s.dict;
    if dict.get(b"Subtype").ok()?.as_name().ok()? != b"Image"
        || s.filters().ok()?.as_slice() != [b"DCTDecode".as_slice()]
        || !matches!(dict.get(b"ColorSpace").ok()?.as_name().ok()?, b"DeviceRGB" | b"DeviceGray")
        || [b"SMask".as_slice(), b"Mask", b"Decode", b"DecodeParms", b"ImageMask", b"SMaskInData"].iter().any(|key| dict.get(key).is_ok())
        || dict.get(b"Width").ok()?.as_i64().ok()? != i64::from(width)
        || dict.get(b"Height").ok()?.as_i64().ok()? != i64::from(height)
    { return None; }
    let bytes = s.content.as_slice();
    let jpeg = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Jpeg);
    (jpeg.into_dimensions().ok()? == (width, height)).then_some(bytes)
}

fn write_unique(folder: &Path, stem: &str, ext: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    temp.write_all(bytes)?;
    for n in 1..=999 {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") };
        match temp.persist_noclobber(folder.join(name)) {
            Ok(_) => return Ok(()),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => temp = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    Err(Error::other("Too many files with the same image name in this folder"))
}

#[derive(Deserialize)]
struct Raster {
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    kind: u8,
    data: String,
}

fn save_raster(out: &Path, stem: &str, width: u32, height: u32, raster: Raster) -> Result<()> {
    use image::ImageEncoder;
    let bad = || Error::other("Invalid PDF raster image");
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 24_000_000
        || raster.x.checked_add(width).is_none_or(|edge| edge > raster.width)
        || raster.y.checked_add(height).is_none_or(|edge| edge > raster.height)
        || raster.data.len() > (MAX_RASTER_BYTES * 4).div_ceil(3) + 4
    { return Err(bad()); }
    let bytes = STANDARD.decode(raster.data).map_err(|_| bad())?;
    let (w, h, x, y) = (width as usize, height as usize, raster.x as usize, raster.y as usize);
    let pixels = raster.width as usize;
    let (channels, color) = match raster.kind {
        1 => (1, image::ExtendedColorType::L8),
        2 => (3, image::ExtendedColorType::Rgb8),
        3 => (4, image::ExtendedColorType::Rgba8),
        _ => return Err(bad()),
    };
    let stride = if raster.kind == 1 { pixels.div_ceil(8) } else { pixels.checked_mul(channels).ok_or_else(bad)? };
    if stride.checked_mul(raster.height as usize) != Some(bytes.len()) || bytes.len() > MAX_RASTER_BYTES {
        return Err(bad());
    }
    let mut packed = Vec::with_capacity(w * h * channels);
    for row in y..y + h {
        let line = &bytes[row * stride..(row + 1) * stride];
        if raster.kind == 1 {
            packed.extend((x..x + w).map(|c| if line[c / 8] & (128 >> (c % 8)) == 0 { 0 } else { 255 }));
        } else {
            packed.extend_from_slice(&line[x * channels..(x + w) * channels]);
        }
    }
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&packed, width, height, color)
        .map_err(|_| Error::other("Could not encode the PDF raster as PNG"))?;
    write_unique(out, stem, "png", &png)
}

fn save_image(export: &Export, image: ExportImage) -> Result<bool> {
    if image.page == 0 || image.number == 0 { return Err(Error::other("Invalid PDF image number")); }
    let stem = format!("page-{:04}-image-{:03}", image.page, image.number);
    let stored = image.source_ref.as_deref().and_then(object_id).and_then(|id| export.pdf.get_object(id).ok());
    if let Some(raster) = image.raster {
        // PDF.js can scale to match a differently sized soft mask. Do not
        // silently export those resampled pixels as original dimensions.
        if let Some(Object::Stream(s)) = stored {
            let dimension = |key: &[u8]| s.dict.get(key).ok().and_then(|v| v.as_i64().ok());
            if dimension(b"Width").is_some_and(|w| w != i64::from(image.width))
                || dimension(b"Height").is_some_and(|h| h != i64::from(image.height))
            { return Ok(false); }
        }
        return save_raster(&export.folder, &stem, image.width, image.height, raster).map(|_| true);
    }
    let Some(Object::Stream(s)) = stored else { return Ok(false); };
    let Some(jpeg) = original_jpeg(s, image.width, image.height) else { return Ok(false); };
    write_unique(&export.folder, &stem, "jpg", jpeg)?;
    Ok(true)
}

#[tauri::command]
pub async fn save_pdf_image(ticket: u32, image: ExportImage) -> Result<bool> {
    let export = ACTIVE.lock().as_ref().filter(|e| e.id == ticket).cloned().ok_or_else(|| Error::other("This PDF image export is no longer active"))?;
    tauri::async_runtime::spawn_blocking(move || save_image(&export, image))
        .await.map_err(|err| Error::other(err.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_standalone_jpeg_but_not_masked_jpeg() {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode(&[80u8; 36], 4, 3, image::ExtendedColorType::Rgb8).unwrap();
        let mut s = Stream::new(lopdf::dictionary! {
            "Subtype" => "Image", "Filter" => "DCTDecode", "ColorSpace" => "DeviceRGB", "Width" => 4, "Height" => 3
        }, bytes.clone());
        assert_eq!(original_jpeg(&s, 4, 3), Some(bytes.as_slice()));
        assert_eq!(original_jpeg(&s, 5, 3), None);
        s.dict.set("SMask", Object::Reference((8, 0)));
        assert_eq!(original_jpeg(&s, 4, 3), None);
        assert_eq!(object_id("99R2"), Some((99, 2)));
    }

    #[test]
    fn collision_keeps_both_files() {
        let folder = tempfile::tempdir().unwrap();
        write_unique(folder.path(), "page-0001-image-001", "jpg", b"first").unwrap();
        write_unique(folder.path(), "page-0001-image-001", "jpg", b"next").unwrap();
        assert_eq!(std::fs::read(folder.path().join("page-0001-image-001.jpg")).unwrap(), b"first");
        assert_eq!(std::fs::read(folder.path().join("page-0001-image-001 (2).jpg")).unwrap(), b"next");
    }

    #[test]
    fn png_requires_the_exact_pixel_dimensions() {
        let folder = tempfile::tempdir().unwrap();
        let export = Export { id: 1, folder: folder.path().to_path_buf(), pdf: Document::new() };
        let expected = image::RgbaImage::from_pixel(9, 11, image::Rgba([24, 33, 55, 120]));
        let image = |width| ExportImage {
            page: 2, number: 1, width, height: 11, source_ref: None,
            raster: Some(Raster { width: 9, height: 11, x: 0, y: 0, kind: 3, data: STANDARD.encode(expected.as_raw()) }),
        };
        assert!(save_image(&export, image(10)).is_err());
        assert!(save_image(&export, image(9)).unwrap());
        assert_eq!(image::open(folder.path().join("page-0002-image-001.png")).unwrap().to_rgba8(), expected);
    }
}
