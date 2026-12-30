use std::cmp::Ordering;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::path::Path;

use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{portrait_dimensions, smart_enhance};

const MAX_SOURCE_DIMENSION: u32 = 12_000;
const MAX_SOURCE_PIXELS: u64 = 64_000_000;
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;
const PORTRAIT_SIZE: u32 = 320;
// The importer writes upright RGB JPEGs with a longest edge of at most 2560px.
const PREVIEW_SOURCE_SIZE: u32 = 2560;
const PREVIEW_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

/// Coordinates in the upright source image, before any firmware rotation.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct CropRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

impl CropRect {
    pub(crate) fn is_valid(self) -> bool {
        let Self { x, y, w, h } = self;
        [x, y, w, h].into_iter().all(|v| (0.0..=1.0).contains(&v))
            && w > 0.0
            && h > 0.0
            && x + w <= 1.0 + f64::EPSILON
            && y + h <= 1.0 + f64::EPSILON
    }
}

pub(crate) struct CropSubject {
    pub(crate) rect: CropRect,
    pub(crate) face: bool,
    pub(crate) named: bool,
    pub(crate) cat_head: Option<CropRect>,
}

pub(crate) fn cover_crop<'a>(
    (source_width, source_height): (u32, u32),
    (width, height): (u32, u32),
    orientation: &str,
    subjects: impl IntoIterator<Item = &'a CropSubject>,
) -> Result<CropRect, String> {
    let (width, height, _) = layout(width, height, orientation)?;
    if source_width == 0 || source_height == 0 {
        return Err("Invalid photo dimensions".into());
    }
    let w = f64::from(width) * f64::from(source_height);
    let h = f64::from(height) * f64::from(source_width);
    // Cover keeps one dimension untouched, so the crop can only slide along a single axis.
    let mut crop = CropRect {
        x: 0.0,
        y: 0.0,
        w: (w / h).min(1.0),
        h: (h / w).min(1.0),
    };
    if crop.w < 1.0 {
        crop.x = subject_offset(crop.w, subjects, |(x, _)| x);
    } else if crop.h < 1.0 {
        crop.y = subject_offset(crop.h, subjects, |(_, y)| y);
    }
    Ok(crop)
}

/// Render the indexer's already EXIF-normalized raster into a portrait-layout JPEG.
/// `out` must end with `_P.jpg` or `_L.jpg`; a completed output is never regenerated.
pub(crate) fn render(
    source: &Path,
    out: &Path,
    width: u32,
    height: u32,
    orientation: &str,
    crop: CropRect,
    smart_enhance: bool,
) -> Result<(), String> {
    let (width, height, landscape) = layout(width, height, orientation)?;
    let suffix = if landscape { "_L.jpg" } else { "_P.jpg" };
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

    let mut source = flatten_on_white(decode(source)?);
    if smart_enhance && let Some(curve) = smart_enhance::analyze(&source) {
        curve.apply(&mut source);
    }
    let (x, w) = pixel_span(crop.x, crop.w, source.width());
    let (y, h) = pixel_span(crop.y, crop.h, source.height());
    let region = imageops::crop_imm(&source, x, y, w, h);
    let mut frame = imageops::resize(&*region, width, height, FilterType::Lanczos3);
    if landscape {
        // The firmware rotates `_L.jpg` pixels counterclockwise when displaying them.
        frame = imageops::rotate90(&frame);
    }
    save_atomic(out, &frame)
}

/// Render only the review crop from the importer's upright source JPEG.
pub(crate) fn render_portrait(source: File, rect: CropRect) -> Result<Vec<u8>, String> {
    let source = preview_source(source)?;
    let (x, y, side) = portrait_crop(rect, source.width(), source.height())?;
    let region = imageops::crop_imm(&source, x, y, side, side);
    let size = side.min(PORTRAIT_SIZE);
    let portrait = imageops::resize(&*region, size, size, FilterType::CatmullRom);
    drop(source);
    let mut bytes = Vec::new();
    encode_jpeg(&mut bytes, &portrait)?;
    Ok(bytes)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn portrait_crop(rect: CropRect, width: u32, height: u32) -> Result<(u32, u32, u32), String> {
    if !rect.is_valid() {
        return Err("Invalid portrait region".into());
    }
    let CropRect { x, y, w, h } = rect;
    // Match the thumbnail fallback: 45% context, then center the square and slide
    // it inside the raster at the edges. Quantize to whole source pixels.
    let side = ((w * f64::from(width)).max(h * f64::from(height)) * 1.45)
        .clamp(1.0, f64::from(width.min(height))) as u32;
    let start = |center, size| {
        let offset: f64 = center * f64::from(size) - f64::from(side) / 2.0;
        offset.round().clamp(0.0, f64::from(size - side)) as u32
    };
    Ok((start(x + w / 2.0, width), start(y + h / 2.0, height), side))
}

/// Resampling can move a photo across the enhancement threshold. Decide from the
/// same upright source as delivery, then apply that curve to the small preview.
pub(crate) fn enhanced_thumbnail(source: File, path: &Path) -> Result<Vec<u8>, String> {
    let mut photo = preview_source(File::open(path).map_err(|err| err.to_string())?)?;
    let Some(curve) = smart_enhance::analyze(&preview_source(source)?) else {
        return fs::read(path).map_err(|err| err.to_string());
    };
    curve.apply(&mut photo);
    let mut bytes = Vec::new();
    encode_jpeg(&mut bytes, &photo)?;
    Ok(bytes)
}

fn preview_source(source: File) -> Result<RgbImage, String> {
    if source.metadata().map_err(|err| err.to_string())?.len() > PREVIEW_SOURCE_BYTES {
        return Err("Preview source is too large".into());
    }
    let decoder = JpegDecoder::new(BufReader::new(source)).map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if !(1..=PREVIEW_SOURCE_SIZE).contains(&width) || !(1..=PREVIEW_SOURCE_SIZE).contains(&height) {
        return Err("Invalid preview source dimensions".into());
    }
    Ok(DynamicImage::from_decoder(decoder)
        .map_err(decode_error)?
        .into_rgb8())
}

fn layout(width: u32, height: u32, orientation: &str) -> Result<(u32, u32, bool), String> {
    let (width, height) = portrait_dimensions(width, height)?;
    match orientation {
        "portrait" => Ok((width, height, false)),
        "landscape" => Ok((height, width, true)),
        _ => Err("Frame orientation must be portrait or landscape".into()),
    }
}

fn subject_offset<'a>(
    length: f64,
    subjects: impl IntoIterator<Item = &'a CropSubject>,
    axis: impl Fn((f64, f64)) -> f64,
) -> f64 {
    let spans: Vec<_> = subjects
        .into_iter()
        .filter_map(|s| {
            let CropRect { x, y, w, h } = s.rect;
            if ![x, y, w, h].into_iter().all(f64::is_finite) {
                return None;
            }
            let start = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
            let end = ((x + w).clamp(0.0, 1.0), (y + h).clamp(0.0, 1.0));
            if start.0 >= end.0 || start.1 >= end.1 {
                return None;
            }
            // Bounded weights favor prominent and named subjects without letting area
            // outweigh the number of people we can keep whole.
            let area = (end.0 - start.0) * (end.1 - start.1);
            let weight = 1.0 + area.sqrt() + f64::from(u8::from(s.named));
            Some((axis(start), axis(end), s.face, weight, s.cat_head))
        })
        .collect();
    // Never trade another subject for a head estimate. If the cat alone is too
    // wide or tall, shift its centered crop only as far as the head needs.
    if let &[(lo, hi, _, _, Some(head))] = spans.as_slice()
        && hi - lo > length
    {
        let size = axis((head.w, head.h));
        let middle = axis((head.x, head.y)) + size / 2.0;
        if size > 0.0 && (lo..=hi).contains(&middle) {
            // Leave 15% breathing room on either side. If that won't fit, center the head.
            let slack = ((length - 1.3 * size) / 2.0).max(0.0);
            let target = f64::midpoint(lo, hi).clamp(middle - slack, middle + slack);
            return (target - length / 2.0).clamp(0.0, 1.0 - length);
        }
    }
    let center = (1.0 - length) / 2.0;
    let score = |start: f64| {
        let end = start + length;
        let mut score = [0.0; 6];
        for &(lo, hi, face, weight, _) in &spans {
            let visible = ((hi.min(end) - lo.max(start)) / (hi - lo)).clamp(0.0, 1.0);
            let kind = if face { 0 } else { 2 };
            // Keep as many faces whole as possible. Compare their visible coverage
            // next, so a face too wide to fit still takes priority over other subjects.
            if start <= lo + f64::EPSILON && end + f64::EPSILON >= hi {
                score[kind] += 1.0;
            }
            score[kind + 1] += visible * weight;
            score[4] -= visible * weight * (lo + hi - start - end).powi(2);
        }
        score[5] = -(start - center).abs();
        score
    };

    // Containment and overlap are governed by where a crop edge crosses a box edge.
    // Also sample between those offsets to leave room around a group when it fits,
    // and center on individual subjects even if they are too wide to fit.
    let mut edges = vec![0.0, 1.0 - length];
    for &(lo, hi, ..) in &spans {
        edges.extend([lo, hi, lo - length, hi - length].map(|x| x.clamp(0.0, 1.0 - length)));
    }
    edges.sort_unstable_by(f64::total_cmp);
    edges.dedup();
    let candidates = edges
        .iter()
        .copied()
        .chain(edges.windows(2).map(|p| f64::midpoint(p[0], p[1])))
        .chain(
            spans
                .iter()
                .map(|&(lo, hi, ..)| ((lo + hi - length) / 2.0).clamp(0.0, 1.0 - length)),
        );

    let mut best = (center, score(center));
    for start in candidates {
        let s = score(start);
        let order = s
            .iter()
            .zip(best.1)
            .find_map(|(&a, b)| ((a - b).abs() > 1e-9).then(|| a.total_cmp(&b)));
        if order == Some(Ordering::Greater) {
            best = (start, s);
        }
    }
    best.0
}

// A cover rect is normalized and the decoder bounds `pixels`. Round outwards to keep
// any partially covered source pixels, including at the edges of a face.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pixel_span(start: f64, length: f64, pixels: u32) -> (u32, u32) {
    let scale = f64::from(pixels);
    let start_px = (start * scale).floor() as u32;
    let end_px = ((start + length) * scale).ceil() as u32;
    (start_px, end_px.min(pixels) - start_px)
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
    let result = encode_jpeg(BufWriter::new(file), frame).and_then(|()| {
        fs::rename(&tmp, out).map_err(|err| format!("Cannot publish frame JPEG: {err}"))
    });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn encode_jpeg(mut writer: impl Write, frame: &RgbImage) -> Result<(), String> {
    JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
        .encode_image(frame)
        .map_err(|err| format!("Cannot encode frame JPEG: {err}"))?;
    writer
        .flush()
        .map_err(|err| format!("Cannot write frame JPEG: {err}"))
}
