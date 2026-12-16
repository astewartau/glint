//! Turning a file into pixels, whatever its format.
//!
//! Every load asks for a `target` long side. JPEGs (and the JPEG previews
//! inside RAW files) are decoded directly at a reduced size by libjpeg-turbo,
//! which is several times faster than decoding everything and shrinking it.
//! The viewer asks for screen size first and full resolution only on zoom.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;
use std::sync::OnceLock;

use egui::{Color32, ColorImage};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use crate::{cr3, raw};

/// Textures larger than this on either side are shrunk (most GPUs allow 16384).
pub const MAX_TEXTURE: u32 = 16384;
/// Vector images are never rendered larger than this.
const MAX_SVG: u32 = 8192;
/// RAW previews smaller than this trigger a full develop instead.
const MIN_RAW_PREVIEW: u32 = 1000;

/// Extensions listed when scanning a folder. Anything else is skipped, so the
/// listing never has to open files.
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "avif", "heic", "heif", "hif",
    "jxl", "tif", "tiff", "bmp", "dib", "ico", "cur", "tga", "dds", "hdr", "exr", "qoi", "ppm",
    "pgm", "pbm", "pnm", "pam", "ff", "farbfeld", "svg", "svgz",
];

/// What a decode is for.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// A strip thumbnail.
    Thumb,
    /// The view, from a smaller embedded preview where one exists (for slow
    /// network folders; the full image follows when shown large).
    Quick,
    /// The view, from the best source.
    Full,
}

pub struct Loaded {
    pub image: ColorImage,
    /// The picture's real size, upright.
    pub full: [u32; 2],
    /// Whether `image` is as detailed as this file gets.
    pub complete: bool,
}

pub fn is_image(path: &Path) -> bool {
    let ext = extension(path);
    EXTENSIONS.contains(&ext.as_str()) || raw::EXTENSIONS.contains(&ext.as_str())
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Decodes `path` upright, aiming for `target` pixels on the long side
/// (more is fine; less only if the file is smaller).
pub fn load(path: &Path, target: u32, mode: Mode) -> Result<Loaded, String> {
    let ext = extension(path);
    if ext == "svg" || ext == "svgz" {
        let side = target.min(MAX_SVG);
        let (image, full) = svg(path, side)?;
        return Ok(Loaded { image, full, complete: side >= MAX_SVG });
    }
    let (img, full) = decode(path, &ext, target, mode)?;
    let complete = img.width().max(img.height()) >= full[0].max(full[1]);
    let image = to_color_image(img, MAX_TEXTURE);
    // Shrinking to fit the GPU is as detailed as it can get, too.
    let complete = complete || image.size[0].max(image.size[1]) as u32 >= MAX_TEXTURE;
    Ok(Loaded { image, full, complete })
}

/// The whole image at full resolution, for copying. SVGs are rendered at
/// 2048 pixels on the long side.
pub fn full_rgba(path: &Path) -> Result<image::RgbaImage, String> {
    let ext = extension(path);
    if ext == "svg" || ext == "svgz" {
        let (img, [w, h]) = svg(path, 2048)?;
        let bytes = img.pixels.iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
        return image::RgbaImage::from_raw(w, h, bytes).ok_or_else(|| "SVG had the wrong size".into());
    }
    decode(path, &ext, u32::MAX, Mode::Full).map(|(img, _)| img.into_rgba8())
}

/// A small version of `path` for the photo strip.
pub fn thumbnail(path: &Path, size: u32) -> Result<ColorImage, String> {
    let ext = extension(path);
    if ext == "svg" || ext == "svgz" {
        return svg(path, size).map(|(img, _)| img);
    }
    let (img, _) = decode(path, &ext, size, Mode::Thumb)?;
    Ok(to_color_image(img.thumbnail(size, size), size))
}

/// Returns the pixels (at least `target` on the long side where possible)
/// and the full upright size.
fn decode(
    path: &Path,
    ext: &str,
    target: u32,
    mode: Mode,
) -> Result<(DynamicImage, [u32; 2]), String> {
    if ext == "cr3" {
        if let Some(result) = canon(path, target, mode) {
            return Ok(result);
        }
    }
    if raw::EXTENSIONS.contains(&ext) {
        return raw_file(path, target);
    }
    match ext {
        "heic" | "heif" | "hif" => return heif(path).map(with_size),
        "jxl" => return jxl(path).map(with_size),
        _ => {}
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        if let Ok(result) = jpeg(&bytes, target, None) {
            return Ok(result);
        }
    }
    // The general decoders, recognising the format by content so wrongly
    // named files still open. Fall back to the others if they fail.
    general(bytes)
        .map(with_size)
        .or_else(|e| heif(path).map(with_size).map_err(|_| e))
        .or_else(|e| jxl(path).map(with_size).map_err(|_| e))
        .or_else(|e| raw_file(path, target).map_err(|_| e))
}

/// A CR3 read directly, touching only the parts of the file needed.
fn canon(path: &Path, target: u32, mode: Mode) -> Option<(DynamicImage, [u32; 2])> {
    let j = match mode {
        Mode::Thumb => cr3::jpeg(path, cr3::Size::Thumb)
            .or_else(|| cr3::jpeg(path, cr3::Size::Preview))?,
        Mode::Quick => cr3::jpeg(path, cr3::Size::Preview)?,
        Mode::Full => cr3::jpeg(path, cr3::Size::Full)?,
    };
    let (mut img, mut full) = jpeg(&j.bytes, target, Some(j.orientation)).ok()?;
    if mode == Mode::Thumb {
        img = trim_black_bands(img);
    }
    if let Some(mut f) = j.full {
        if swaps_axes(j.orientation) {
            f.swap(0, 1);
        }
        full = f;
    }
    Some((img, full))
}

/// Removes the black bands Canon pads its 4:3 thumbnail with.
fn trim_black_bands(img: DynamicImage) -> DynamicImage {
    let luma = img.to_luma8();
    let (w, h) = luma.dimensions();
    let dark_row = |y: u32| (0..w).map(|x| luma.get_pixel(x, y)[0] as u32).sum::<u32>() < 12 * w;
    let dark_col = |x: u32| (0..h).map(|y| luma.get_pixel(x, y)[0] as u32).sum::<u32>() < 12 * h;
    let top = (0..h).take_while(|&y| dark_row(y)).count() as u32;
    let bottom = (0..h).rev().take_while(|&y| dark_row(y)).count() as u32;
    let left = (0..w).take_while(|&x| dark_col(x)).count() as u32;
    let right = (0..w).rev().take_while(|&x| dark_col(x)).count() as u32;
    if top + bottom >= h / 2 || left + right >= w / 2 {
        return img; // a genuinely dark picture, not padding
    }
    img.crop_imm(left, top, w - left - right, h - top - bottom)
}

fn with_size(img: DynamicImage) -> (DynamicImage, [u32; 2]) {
    let size = [img.width(), img.height()];
    (img, size)
}

#[cfg(feature = "fast-jpeg")]
/// Decodes a JPEG at the smallest of libjpeg-turbo's built-in scales that is
/// still at least `target` on the long side. `orientation` overrides the
/// JPEG's own EXIF (for RAW previews, whose rotation is in the RAW file).
fn jpeg(
    bytes: &[u8],
    target: u32,
    orientation: Option<Orientation>,
) -> Result<(DynamicImage, [u32; 2]), String> {
    use turbojpeg::{Colorspace, Decompressor, Image, PixelFormat, ScalingFactor};
    let mut d = Decompressor::new().map_err(|e| e.to_string())?;
    let header = d.read_header(bytes).map_err(|e| e.to_string())?;
    if matches!(header.colorspace, Colorspace::CMYK | Colorspace::YCCK) {
        return Err("CMYK JPEG".into());
    }
    let long = header.width.max(header.height);
    let factor = [
        ScalingFactor::ONE_EIGHTH,
        ScalingFactor::ONE_QUARTER,
        ScalingFactor::ONE_HALF,
    ]
    .into_iter()
    .find(|f| f.scale(long) >= target as usize)
    .unwrap_or(ScalingFactor::ONE);
    d.set_scaling_factor(factor).map_err(|e| e.to_string())?;
    let scaled = header.scaled(factor);
    let mut out = Image {
        pixels: vec![0u8; 4 * scaled.width * scaled.height],
        width: scaled.width,
        pitch: 4 * scaled.width,
        height: scaled.height,
        format: PixelFormat::RGBA,
    };
    d.decompress(bytes, out.as_deref_mut()).map_err(|e| e.to_string())?;
    let mut img = DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(scaled.width as u32, scaled.height as u32, out.pixels)
            .ok_or("JPEG had the wrong size")?,
    );
    let orientation = orientation.or_else(|| exif_orientation(Cursor::new(bytes)));
    let mut full = [header.width as u32, header.height as u32];
    if let Some(o) = orientation {
        img.apply_orientation(o);
        if swaps_axes(o) {
            full.swap(0, 1);
        }
    }
    Ok((img, full))
}

/// Decodes a JPEG in full with the pure-Rust decoder (builds without
/// libjpeg-turbo). `orientation` overrides the JPEG's own EXIF.
#[cfg(not(feature = "fast-jpeg"))]
fn jpeg(
    bytes: &[u8],
    _target: u32,
    orientation: Option<Orientation>,
) -> Result<(DynamicImage, [u32; 2]), String> {
    let mut decoder =
        image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let own = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation.or(own) {
        img.apply_orientation(o);
    }
    Ok(with_size(img))
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn general(bytes: Vec<u8>) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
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

#[cfg(not(feature = "heif"))]
fn heif(_path: &Path) -> Result<DynamicImage, String> {
    Err("HEIC support isn't included in this build".into())
}

#[cfg(feature = "heif")]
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

fn raw_file(path: &Path, target: u32) -> Result<(DynamicImage, [u32; 2]), String> {
    match raw::preview(path) {
        Ok((raw::Preview::Jpeg(bytes), orientation)) => {
            if let Ok(r) = jpeg(&bytes, target, Some(orientation)) {
                if r.1[0].max(r.1[1]) >= MIN_RAW_PREVIEW {
                    return Ok(r);
                }
            }
        }
        Ok((raw::Preview::Image(mut img), orientation)) => {
            if img.width().max(img.height()) >= MIN_RAW_PREVIEW {
                img.apply_orientation(orientation);
                return Ok(with_size(img));
            }
        }
        Err(_) => {}
    }
    raw::develop(path).map(with_size)
}

#[cfg(feature = "fast-jpeg")]
fn exif_orientation<R: std::io::BufRead + std::io::Seek>(mut reader: R) -> Option<Orientation> {
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    Orientation::from_exif(field.value.get_uint(0)? as u8)
}

fn svg(path: &Path, side: u32) -> Result<(ColorImage, [u32; 2]), String> {
    use resvg::{tiny_skia, usvg};
    static OPTIONS: OnceLock<usvg::Options<'static>> = OnceLock::new();
    let options = OPTIONS.get_or_init(svg_options);
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let tree = usvg::Tree::from_data(&data, options).map_err(|e| e.to_string())?;
    let size = tree.size();
    // Vectors have no native size worth keeping: render at `side` so they
    // stay crisp at the size shown.
    let scale = side as f32 / size.width().max(size.height()).max(1.0);
    let w = (size.width() * scale).round().max(1.0) as u32;
    let h = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("SVG is empty")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let img = ColorImage::from_rgba_premultiplied([w as usize, h as usize], pixmap.data());
    Ok((img, [w, h]))
}

/// SVG options with the system's fonts, resolved the way other desktop apps
/// resolve them: a missing family (Helvetica, say) becomes fontconfig's
/// substitute, rather than whatever font happens to contain the letters.
fn svg_options() -> resvg::usvg::Options<'static> {
    use resvg::usvg::{self, fontdb, FontFamily, FontResolver, FontStretch, FontStyle};
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    let mut o = usvg::Options::default();
    let db = Arc::make_mut(&mut o.fontdb);
    db.load_system_fonts();
    let known: Arc<HashSet<String>> = Arc::new(
        db.faces()
            .flat_map(|f| f.families.iter().map(|(name, _)| name.to_lowercase()))
            .collect(),
    );
    // The first of fontconfig's ranked substitutes that can actually be loaded.
    let cache: Arc<Mutex<HashMap<String, Option<String>>>> = Arc::default();
    let substitute = {
        let known = known.clone();
        move |family: &str| -> Option<String> {
            if known.contains(&family.to_lowercase()) {
                return Some(family.to_string());
            }
            let mut cache = cache.lock().unwrap();
            cache
                .entry(family.to_lowercase())
                .or_insert_with(|| {
                    let out = std::process::Command::new("fc-match")
                        .args(["-s", "-f", "%{family[0]}\n", family])
                        .output()
                        .ok()?;
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .take(30)
                        .find(|f| known.contains(&f.to_lowercase()))
                        .map(String::from)
                })
                .clone()
        }
    };
    if let Some(f) = substitute("serif") {
        db.set_serif_family(f);
    }
    if let Some(f) = substitute("sans-serif") {
        db.set_sans_serif_family(f);
    }
    if let Some(f) = substitute("monospace") {
        db.set_monospace_family(f);
    }

    o.font_resolver = FontResolver {
        select_font: Box::new(move |font, db| {
            let names: Vec<String> = font
                .families()
                .iter()
                .filter_map(|f| match f {
                    FontFamily::Named(n) => substitute(n),
                    _ => None,
                })
                .collect();
            let mut families: Vec<fontdb::Family> = Vec::new();
            let mut named = names.iter();
            for f in font.families() {
                families.push(match f {
                    FontFamily::Serif => fontdb::Family::Serif,
                    FontFamily::SansSerif => fontdb::Family::SansSerif,
                    FontFamily::Cursive => fontdb::Family::Cursive,
                    FontFamily::Fantasy => fontdb::Family::Fantasy,
                    FontFamily::Monospace => fontdb::Family::Monospace,
                    FontFamily::Named(n) => match named.next() {
                        Some(sub) => fontdb::Family::Name(sub),
                        None => fontdb::Family::Name(n),
                    },
                });
            }
            families.push(fontdb::Family::SansSerif);
            let stretch = match font.stretch() {
                FontStretch::UltraCondensed => fontdb::Stretch::UltraCondensed,
                FontStretch::ExtraCondensed => fontdb::Stretch::ExtraCondensed,
                FontStretch::Condensed => fontdb::Stretch::Condensed,
                FontStretch::SemiCondensed => fontdb::Stretch::SemiCondensed,
                FontStretch::Normal => fontdb::Stretch::Normal,
                FontStretch::SemiExpanded => fontdb::Stretch::SemiExpanded,
                FontStretch::Expanded => fontdb::Stretch::Expanded,
                FontStretch::ExtraExpanded => fontdb::Stretch::ExtraExpanded,
                FontStretch::UltraExpanded => fontdb::Stretch::UltraExpanded,
            };
            let style = match font.style() {
                FontStyle::Normal => fontdb::Style::Normal,
                FontStyle::Italic => fontdb::Style::Italic,
                FontStyle::Oblique => fontdb::Style::Oblique,
            };
            db.query(&fontdb::Query {
                families: &families,
                weight: fontdb::Weight(font.weight()),
                stretch,
                style,
            })
        }),
        // For characters the chosen font lacks: any font with the character,
        // except symbol fonts, which map ordinary letters to Greek and dingbats.
        select_fallback: Box::new(|c, used, db| {
            let base = db.face(*used.first()?)?.clone();
            let is_symbol = |face: &fontdb::FaceInfo| {
                face.families.iter().any(|(n, _)| {
                    let n = n.to_lowercase();
                    ["symbol", "dingbat", "wingding", "webdings"].iter().any(|s| n.contains(s))
                })
            };
            let mut candidates: Vec<&fontdb::FaceInfo> = db
                .faces()
                .filter(|f| !used.contains(&f.id) && !(c.is_alphanumeric() && is_symbol(f)))
                .collect();
            // Prefer the same style and weight as the font being replaced.
            candidates.sort_by_key(|f| (f.style != base.style, f.weight.0.abs_diff(base.weight.0)));
            let has_char = |id| {
                db.with_face_data(id, |data, index| {
                    ttf_parser::Face::parse(data, index)
                        .is_ok_and(|face| face.glyph_index(c).is_some())
                })
                .unwrap_or(false)
            };
            candidates.into_iter().find(|f| has_char(f.id)).map(|f| f.id)
        }),
    };
    o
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
