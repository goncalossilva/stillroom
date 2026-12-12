use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, Rgb, RgbImage};
use uuid::Uuid;

use super::portrait_dimensions;

const MAX_SOURCE_DIMENSION: u32 = 12_000;
const MAX_SOURCE_PIXELS: u64 = 64_000_000;
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;

/// Render the indexer's already EXIF-normalized raster into a portrait-layout JPEG.
/// `out` is a cache key chosen by the caller and must end with `_P.jpg` or `_L.jpg`.
/// Include the source revision, panel dimensions, and orientation in that key.
pub fn render(
    source: &Path,
    out: &Path,
    width: u32,
    height: u32,
    orientation: &str,
) -> Result<(), String> {
    let (width, height) = portrait_dimensions(width, height)?;
    let (suffix, landscape) = match orientation {
        "portrait" => ("_P.jpg", false),
        "landscape" => ("_L.jpg", true),
        _ => return Err("Frame orientation must be portrait or landscape".into()),
    };
    if !out
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(suffix))
    {
        return Err(format!("Rendition filename must end with {suffix}"));
    }
    match fs::symlink_metadata(out) {
        Ok(metadata) if !metadata.is_file() => {
            return Err("Rendition cache path is not a regular file".into());
        }
        Ok(metadata) if metadata.len() > 0 => return Ok(()),
        Ok(_) => {} // Replace a stale empty output.
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Cannot read the rendition cache: {err}")),
    }

    let source = decode(source)?;
    let (target_width, target_height) = if landscape {
        (height, width)
    } else {
        (width, height)
    };
    let resized = DynamicImage::ImageRgb8(flatten_on_white(source))
        .resize(target_width, target_height, FilterType::Lanczos3)
        .into_rgb8();
    let mut frame = RgbImage::from_pixel(target_width, target_height, Rgb([255; 3]));
    let x = i64::from((target_width - resized.width()) / 2);
    let y = i64::from((target_height - resized.height()) / 2);
    imageops::replace(&mut frame, &resized, x, y);
    if landscape {
        // The firmware rotates `_L.jpg` pixels counterclockwise when displaying them.
        frame = imageops::rotate90(&frame);
    }
    save_atomic(out, &frame)
}

fn decode(source: &Path) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::open(source)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|err| format!("Cannot open the photo raster: {err}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return Err("Photo raster is too large to render".into());
    }
    DynamicImage::from_decoder(decoder).map_err(decode_error)
}

fn decode_error(err: image::ImageError) -> String {
    format!("Cannot decode the photo raster: {err}")
}

fn flatten_on_white(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0;
        let alpha = u16::from(alpha);
        Rgb([red, green, blue].map(|c| {
            let blended = (u16::from(c) * alpha + 255 * (255 - alpha) + 127) / 255;
            u8::try_from(blended).unwrap_or(255)
        }))
    })
}

fn save_atomic(out: &Path, frame: &RgbImage) -> Result<(), String> {
    let directory = out
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory).map_err(|err| format!("Cannot create rendition cache: {err}"))?;
    let tmp = directory.join(format!(".rendition-{}.tmp", Uuid::new_v4().simple()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|err| format!("Cannot open a cache temporary file: {err}"))?;
    let result = encode_jpeg(file, frame).and_then(|()| {
        fs::rename(&tmp, out).map_err(|err| format!("Cannot publish frame JPEG: {err}"))
    });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn encode_jpeg(file: File, frame: &RgbImage) -> Result<(), String> {
    let mut writer = BufWriter::new(file);
    JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
        .encode_image(frame)
        .map_err(|err| format!("Cannot encode frame JPEG: {err}"))?;
    writer
        .flush()
        .map_err(|err| format!("Cannot write frame JPEG: {err}"))
}
