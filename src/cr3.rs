//! Canon CR3 files, read directly.
//!
//! A CR3 is an ISO media file whose first ~100 KB hold a 160×120 thumbnail,
//! a 1620×1080 preview and the location of a full-size JPEG. Reading just
//! those pieces touches a small part of a 25 MB file, which matters most on
//! a network folder. libraw remains the fallback for anything unexpected.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use image::metadata::Orientation;

/// Canon's metadata box inside `moov`, holding CMT1–4 and THMB.
const CANON_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];

pub enum Size {
    /// The 160×120 thumbnail (black bands trimmed by the caller).
    Thumb,
    /// The 1620×1080 preview.
    Preview,
    /// The full-size JPEG.
    Full,
}

pub struct Jpeg {
    pub bytes: Vec<u8>,
    pub orientation: Orientation,
    /// The full image's size as stored (before orientation).
    pub full: Option<[u32; 2]>,
}

/// The file's start: everything up to the end of `moov` and the boxes after
/// it that hold the preview.
fn head(file: &mut File) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 256 * 1024];
    let n = read_fully(file, &mut buf)?;
    buf.truncate(n);
    Some(buf)
}

fn read_fully(file: &mut File, buf: &mut [u8]) -> Option<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    Some(n)
}

/// Iterates the boxes in `data[start..end]` as (type, content start, box end).
fn boxes(data: &[u8], start: usize, end: usize) -> impl Iterator<Item = ([u8; 4], usize, usize)> + '_ {
    let mut i = start;
    std::iter::from_fn(move || {
        if i + 8 > end.min(data.len()) {
            return None;
        }
        let size = u32::from_be_bytes(data[i..i + 4].try_into().ok()?) as usize;
        let kind: [u8; 4] = data[i + 4..i + 8].try_into().ok()?;
        let (size, header) = match size {
            0 => (end - i, 8),
            1 => {
                let big = u64::from_be_bytes(data.get(i + 8..i + 16)?.try_into().ok()?);
                (big as usize, 16)
            }
            s => (s, 8),
        };
        if size < header {
            return None;
        }
        let item = (kind, i + header, i + size);
        i += size;
        Some(item)
    })
}

fn child(data: &[u8], start: usize, end: usize, kind: &[u8; 4]) -> Option<(usize, usize)> {
    boxes(data, start, end)
        .find(|(k, _, _)| k == kind)
        .map(|(_, s, e)| (s, e.min(data.len())))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Reads the requested JPEG out of a CR3 file.
pub fn jpeg(path: &Path, size: Size) -> Option<Jpeg> {
    let mut file = File::open(path).ok()?;
    let data = head(&mut file)?;
    if data.get(4..12)? != b"ftypcrx " {
        return None;
    }
    let (moov, moov_end) = child(&data, 0, data.len(), b"moov")?;
    let (canon, canon_end) = boxes(&data, moov, moov_end)
        .find(|(k, s, _)| k == b"uuid" && data.get(*s..*s + 16) == Some(&CANON_UUID[..]))
        .map(|(_, s, e)| (s + 16, e.min(data.len())))?;
    let orientation = child(&data, canon, canon_end, b"CMT1")
        .and_then(|(s, e)| tiff_orientation(&data[s..e]))
        .unwrap_or(Orientation::NoTransforms);
    // The first track is the full-size JPEG; its header records the size.
    let trak = child(&data, moov, moov_end, b"trak");
    let full = trak
        .and_then(|(s, e)| child(&data, s, e, b"tkhd"))
        .and_then(|(s, _)| {
            let at = if data.get(s)? == &1 { s + 88 } else { s + 76 };
            Some([be32(&data, at)? >> 16, be32(&data, at + 4)? >> 16])
        })
        .filter(|[w, h]| *w > 0 && *h > 0);

    let bytes = match size {
        Size::Thumb => {
            // THMB: version/flags, width, height, JPEG length, reserved, JPEG.
            let (s, e) = child(&data, canon, canon_end, b"THMB")?;
            let len = be32(&data, s + 8)? as usize;
            data.get(s + 16..(s + 16 + len).min(e))?.to_vec()
        }
        Size::Preview => {
            // PRVW sits in its own uuid box after `moov`; its JPEG length
            // directly precedes the JPEG.
            let at = find(&data, b"PRVW")?;
            let soi = at + find(data.get(at..at + 64)?, &[0xFF, 0xD8, 0xFF])?;
            let len = be32(&data, soi - 4)? as usize;
            match data.get(soi..soi + len) {
                Some(b) => b.to_vec(),
                None => read_at(&mut file, soi as u64, len)?,
            }
        }
        Size::Full => {
            // The first track's single sample is the full-size JPEG.
            let (trak, trak_end) = trak?;
            let (mdia, mdia_end) = child(&data, trak, trak_end, b"mdia")?;
            let (minf, minf_end) = child(&data, mdia, mdia_end, b"minf")?;
            let (stbl, stbl_end) = child(&data, minf, minf_end, b"stbl")?;
            let (stsz, _) = child(&data, stbl, stbl_end, b"stsz")?;
            let len = match be32(&data, stsz + 4)? {
                0 => be32(&data, stsz + 12)?,
                n => n,
            } as usize;
            let offset = if let Some((co64, _)) = child(&data, stbl, stbl_end, b"co64") {
                u64::from_be_bytes(data.get(co64 + 8..co64 + 16)?.try_into().ok()?)
            } else {
                let (stco, _) = child(&data, stbl, stbl_end, b"stco")?;
                be32(&data, stco + 8)? as u64
            };
            read_at(&mut file, offset, len)?
        }
    };
    bytes.starts_with(&[0xFF, 0xD8]).then_some(Jpeg { bytes, orientation, full })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    // Guard against nonsense lengths in a damaged file.
    if len == 0 || len > 200 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    (read_fully(file, &mut buf)? == len).then_some(buf)
}

/// The Orientation tag from CMT1, which is a small TIFF holding IFD0.
fn tiff_orientation(tiff: &[u8]) -> Option<Orientation> {
    let exif = exif::Reader::new().read_raw(tiff.to_vec()).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    Orientation::from_exif(field.value.get_uint(0)? as u8)
}
