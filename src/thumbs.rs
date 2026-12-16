//! The shared freedesktop thumbnail cache (`~/.cache/thumbnails`), the same
//! one Dolphin and other file managers use, so folders already browsed there
//! show their photo strip at once, and thumbnails made here help them too.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use egui::ColorImage;
use md5::{Digest, Md5};

pub const SIZE: u32 = 128;

fn cache_root() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("thumbnails"))
}

struct Key {
    uri: String,
    name: String,
    mtime: u64,
}

fn key(path: &Path) -> Option<Key> {
    let abs = fs::canonicalize(path).ok()?;
    let uri = url::Url::from_file_path(&abs).ok()?.to_string();
    let mtime = fs::metadata(&abs)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    let name = format!("{:x}.png", Md5::digest(uri.as_bytes()));
    Some(Key { uri, name, mtime })
}

/// A cached thumbnail for `path`, if one exists and is up to date.
pub fn cached(path: &Path) -> Option<ColorImage> {
    let root = cache_root()?;
    let key = key(path)?;
    for dir in ["normal", "large", "x-large"] {
        let file = root.join(dir).join(&key.name);
        let Ok(bytes) = fs::read(&file) else { continue };
        if !fresh(&bytes, key.mtime) {
            continue;
        }
        let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) else {
            continue;
        };
        let img = if img.width().max(img.height()) > SIZE {
            img.thumbnail(SIZE, SIZE)
        } else {
            img
        };
        let size = [img.width() as usize, img.height() as usize];
        return Some(ColorImage::from_rgba_unmultiplied(size, &img.into_rgba8()));
    }
    None
}

/// The thumbnail is current if its recorded modification time matches.
fn fresh(png_bytes: &[u8], mtime: u64) -> bool {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let Ok(reader) = decoder.read_info() else {
        return false;
    };
    let info = reader.info();
    let recorded = info
        .uncompressed_latin1_text
        .iter()
        .find(|t| t.keyword == "Thumb::MTime")
        .map(|t| t.text.clone())
        .or_else(|| {
            info.utf8_text
                .iter()
                .find(|t| t.keyword == "Thumb::MTime")
                .and_then(|t| t.get_text().ok())
        });
    recorded.and_then(|t| t.trim().parse::<u64>().ok()) == Some(mtime)
}

/// Saves a thumbnail for `path` in the shared cache. Failures are ignored:
/// the cache is only a speed-up.
pub fn store(path: &Path, img: &ColorImage) {
    let (Some(root), Some(key)) = (cache_root(), key(path)) else {
        return;
    };
    // Never thumbnail the thumbnail cache itself.
    if key.uri.contains("/.cache/thumbnails/") {
        return;
    }
    let dir = root.join("normal");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    let _ = builder.create(&dir);
    let tmp = dir.join(format!(".glint-{}-{}", std::process::id(), key.name));
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&tmp)?;
        let [w, h] = img.size;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.add_text_chunk("Thumb::URI".into(), key.uri.clone())?;
        encoder.add_text_chunk("Thumb::MTime".into(), key.mtime.to_string())?;
        encoder.add_text_chunk("Software".into(), "glint".into())?;
        let mut writer = encoder.write_header()?;
        let mut data = Vec::with_capacity(w * h * 4);
        for p in &img.pixels {
            data.extend_from_slice(&p.to_srgba_unmultiplied());
        }
        writer.write_image_data(&data)?;
        writer.finish()?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            let _ = fs::rename(&tmp, dir.join(&key.name));
        }
        Err(_) => {
            let _ = fs::remove_file(&tmp);
        }
    }
}
