//! Turning a file into pixels, whatever its format.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::OnceLock;

use egui::{Color32, ColorImage};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use crate::raw;

/// Extensions listed when scanning a folder. Anything else is skipped, so the
/// listing never has to open files.
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "avif", "heic", "heif", "hif",
    "jxl", "tif", "tiff", "bmp", "dib", "ico", "cur", "tga", "dds", "hdr", "exr", "qoi", "ppm",
    "pgm", "pbm", "pnm", "pam", "ff", "farbfeld", "svg", "svgz",
];

pub fn is_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    EXTENSIONS.contains(&ext.as_str()) || raw::EXTENSIONS.contains(&ext.as_str())
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Decodes `path`, upright, at no more than `max_side` pixels on its long side.
/// Returns the pixels ready for upload plus the image's full size.
pub fn load(path: &Path, max_side: u32) -> Result<(ColorImage, [u32; 2]), String> {
    let ext = extension(path);
    if ext == "svg" || ext == "svgz" {
        return svg(path, max_side);
    }
    let img = decode(path, &ext, max_side.min(1600))?;
    let full = [img.width(), img.height()];
    Ok((to_color_image(img, max_side), full))
}

/// A small version of `path` for the photo strip.
pub fn thumbnail(path: &Path, size: u32) -> Result<ColorImage, String> {
    let ext = extension(path);
    if ext == "svg" || ext == "svgz" {
        return svg(path, size).map(|(img, _)| img);
    }
    // Any embedded RAW preview is big enough for a thumbnail.
    let img = decode(path, &ext, 0)?;
    Ok(to_color_image(img.thumbnail(size, size), size))
}

fn decode(path: &Path, ext: &str, min_raw_preview: u32) -> Result<DynamicImage, String> {
    if raw::EXTENSIONS.contains(&ext) {
        return raw_file(path, min_raw_preview);
    }
    match ext {
        "heic" | "heif" | "hif" => return heif(path),
        "jxl" => return jxl(path),
        _ => {}
    }
    // The general decoders, recognising the format by content so wrongly
    // named files still open. Fall back to the others if they fail.
    general(path)
        .or_else(|e| heif(path).map_err(|_| e))
        .or_else(|e| jxl(path).map_err(|_| e))
        .or_else(|e| raw_file(path, min_raw_preview).map_err(|_| e))
}

fn general(path: &Path) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    reader.limits(Limits::no_limits());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

fn heif(path: &Path) -> Result<DynamicImage, String> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    static LIB: OnceLock<LibHeif> = OnceLock::new();
    let lib = LIB.get_or_init(LibHeif::new);
    let ctx = HeifContext::read_from_file(path.to_str().ok_or("path is not UTF-8")?)
        .map_err(|e| e.to_string())?;
    let handle = ctx.primary_image_handle().map_err(|e| e.to_string())?;
    // libheif applies the file's rotation and mirroring while decoding.
    let img = lib
        .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgba), None)
        .map_err(|e| e.to_string())?;
    let planes = img.planes();
    let plane = planes.interleaved.ok_or("no interleaved plane")?;
    let (w, h) = (plane.width as usize, plane.height as usize);
    let mut buf = Vec::with_capacity(w * h * 4);
    for row in plane.data.chunks(plane.stride).take(h) {
        buf.extend_from_slice(&row[..w * 4]);
    }
    image::RgbaImage::from_raw(w as u32, h as u32, buf)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| "HEIF image had the wrong size".into())
}

fn jxl(path: &Path) -> Result<DynamicImage, String> {
    let file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let decoder = jxl_oxide::integration::JxlDecoder::new(file).map_err(|e| e.to_string())?;
    DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())
}

fn raw_file(path: &Path, min_preview: u32) -> Result<DynamicImage, String> {
    let (mut img, upright) = raw::decode(path, min_preview)?;
    if !upright {
        if let Some(o) = exif_orientation(path) {
            img.apply_orientation(o);
        }
    }
    Ok(img)
}

fn exif_orientation(path: &Path) -> Option<image::metadata::Orientation> {
    let file = File::open(path).ok()?;
    let exif = exif::Reader::new()
        .read_from_container(&mut BufReader::new(file))
        .ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    let value = field.value.get_uint(0)?;
    image::metadata::Orientation::from_exif(value as u8)
}

fn svg(path: &Path, max_side: u32) -> Result<(ColorImage, [u32; 2]), String> {
    use resvg::{tiny_skia, usvg};
    static OPTIONS: OnceLock<usvg::Options<'static>> = OnceLock::new();
    let options = OPTIONS.get_or_init(|| {
        let mut o = usvg::Options::default();
        std::sync::Arc::make_mut(&mut o.fontdb).load_system_fonts();
        o
    });
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let tree = usvg::Tree::from_data(&data, options).map_err(|e| e.to_string())?;
    let size = tree.size();
    // Vectors have no native size worth keeping: render at `max_side` so they
    // stay crisp when zoomed.
    let long = size.width().max(size.height()).max(1.0);
    let scale = max_side as f32 / long;
    let w = (size.width() * scale).round().max(1.0) as u32;
    let h = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("SVG is empty")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let img = ColorImage::from_rgba_premultiplied([w as usize, h as usize], pixmap.data());
    Ok((img, [w, h]))
}

/// Converts to egui's premultiplied pixels, shrinking to `max_side` if needed.
fn to_color_image(img: DynamicImage, max_side: u32) -> ColorImage {
    let img = if img.width().max(img.height()) > max_side {
        img.resize(max_side, max_side, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let size = [img.width() as usize, img.height() as usize];
    let rgba = img.into_rgba8().into_raw();
    if rgba.chunks_exact(4).all(|p| p[3] == 255) {
        // Opaque pixels are the same premultiplied or not, so reuse the buffer.
        match bytemuck::allocation::try_cast_vec::<u8, Color32>(rgba) {
            Ok(pixels) => ColorImage { size, pixels },
            Err((_, rgba)) => ColorImage::from_rgba_unmultiplied(size, &rgba),
        }
    } else {
        ColorImage::from_rgba_unmultiplied(size, &rgba)
    }
}
