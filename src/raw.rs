//! Camera RAW files through the system libraw.
//!
//! Almost every RAW file carries a full-size JPEG preview made by the camera.
//! Showing that is instant and matches what the camera displayed, so it is the
//! first choice; a full demosaic only happens when the preview is missing or tiny.

use std::path::Path;

use image::metadata::Orientation;
use image::DynamicImage;

/// Extensions handed to libraw rather than the general decoders.
pub const EXTENSIONS: &[&str] = &[
    "3fr", "ari", "arw", "bay", "cr2", "cr3", "crw", "dcr", "dng", "erf", "fff", "iiq", "k25",
    "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "rwl", "sr2",
    "srf", "srw", "x3f",
];

#[cfg(feature = "libraw")]
pub use libraw::{develop, preview};

#[cfg(not(feature = "libraw"))]
pub fn preview(_path: &Path) -> Result<(Preview, Orientation), String> {
    Err("RAW decoding through libraw isn't included in this build".into())
}

#[cfg(not(feature = "libraw"))]
pub fn develop(_path: &Path) -> Result<DynamicImage, String> {
    Err("RAW decoding through libraw isn't included in this build".into())
}

/// What a RAW file can show quickly.
#[cfg_attr(not(feature = "libraw"), allow(dead_code))]
pub enum Preview {
    /// The camera's embedded JPEG, still compressed, so it can be decoded at
    /// whatever size is needed.
    Jpeg(Vec<u8>),
    Image(DynamicImage),
}

#[cfg(feature = "libraw")]
mod libraw {
use super::*;
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uint, c_ushort, c_void};
use image::RgbImage;

#[repr(C)]
struct ProcessedImage {
    kind: c_int,
    height: c_ushort,
    width: c_ushort,
    colors: c_ushort,
    bits: c_ushort,
    data_size: c_uint,
    data: [u8; 1],
}

const IMAGE_JPEG: c_int = 1;
const IMAGE_BITMAP: c_int = 2;
const IMAGE_JPEGXL: c_int = 3;

#[link(name = "raw_r")]
extern "C" {
    fn libraw_init(flags: c_uint) -> *mut c_void;
    fn libraw_open_file(lr: *mut c_void, path: *const c_char) -> c_int;
    fn libraw_unpack_thumb(lr: *mut c_void) -> c_int;
    fn libraw_unpack(lr: *mut c_void) -> c_int;
    fn libraw_dcraw_process(lr: *mut c_void) -> c_int;
    fn libraw_dcraw_make_mem_thumb(lr: *mut c_void, errc: *mut c_int) -> *mut ProcessedImage;
    fn libraw_dcraw_make_mem_image(lr: *mut c_void, errc: *mut c_int) -> *mut ProcessedImage;
    fn libraw_dcraw_clear_mem(img: *mut ProcessedImage);
    fn libraw_set_output_bps(lr: *mut c_void, value: c_int);
    fn libraw_close(lr: *mut c_void);
}

/// The start of `libraw_data_t`, up to the rotation libraw read from the file.
#[repr(C)]
struct DataHead {
    image: *mut c_void,
    sizes: [c_ushort; 8],
    raw_pitch: c_uint,
    pixel_aspect: f64,
    flip: c_int,
}

struct Handle(*mut c_void);

impl Handle {
    /// How to turn the camera's preview upright.
    fn orientation(&self) -> Orientation {
        match unsafe { (*(self.0 as *const DataHead)).flip } {
            3 => Orientation::Rotate180,
            5 => Orientation::Rotate270,
            6 => Orientation::Rotate90,
            _ => Orientation::NoTransforms,
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { libraw_close(self.0) }
    }
}

struct Mem(*mut ProcessedImage);

impl Drop for Mem {
    fn drop(&mut self) {
        unsafe { libraw_dcraw_clear_mem(self.0) }
    }
}

impl Mem {
    fn header(&self) -> &ProcessedImage {
        unsafe { &*self.0 }
    }

    fn bytes(&self) -> &[u8] {
        let h = self.header();
        unsafe { std::slice::from_raw_parts(h.data.as_ptr(), h.data_size as usize) }
    }
}

fn open(path: &Path) -> Result<Handle, String> {
    let cpath = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let lr = Handle(unsafe { libraw_init(0) });
    if lr.0.is_null() {
        return Err("libraw failed to start".into());
    }
    if unsafe { libraw_open_file(lr.0, cpath.as_ptr()) } != 0 {
        return Err("libraw could not open the file".into());
    }
    Ok(lr)
}

/// The largest preview embedded in the file, and the rotation it needs.
pub fn preview(path: &Path) -> Result<(Preview, Orientation), String> {
    let lr = open(path)?;
    if unsafe { libraw_unpack_thumb(lr.0) } != 0 {
        return Err("no embedded preview".into());
    }
    let mut err = 0;
    let mem = unsafe { libraw_dcraw_make_mem_thumb(lr.0, &mut err) };
    if mem.is_null() {
        return Err("no embedded preview".into());
    }
    let mem = Mem(mem);
    let preview = if mem.header().kind == IMAGE_JPEG {
        Preview::Jpeg(mem.bytes().to_vec())
    } else {
        Preview::Image(processed_to_image(&mem)?)
    };
    Ok((preview, lr.orientation()))
}

/// A full demosaic of the sensor data, already rotated. Slow; used only when
/// the file has no usable preview.
pub fn develop(path: &Path) -> Result<DynamicImage, String> {
    let lr = open(path)?;
    unsafe { libraw_set_output_bps(lr.0, 8) };
    if unsafe { libraw_unpack(lr.0) } != 0 || unsafe { libraw_dcraw_process(lr.0) } != 0 {
        return Err("libraw could not decode the file".into());
    }
    let mut err = 0;
    let mem = unsafe { libraw_dcraw_make_mem_image(lr.0, &mut err) };
    if mem.is_null() {
        return Err(format!("libraw could not render the image (error {err})"));
    }
    processed_to_image(&Mem(mem))
}

fn processed_to_image(mem: &Mem) -> Result<DynamicImage, String> {
    let h = mem.header();
    match h.kind {
        IMAGE_JPEG => image::load_from_memory_with_format(mem.bytes(), image::ImageFormat::Jpeg)
            .map_err(|e| e.to_string()),
        IMAGE_JPEGXL => {
            let decoder = jxl_oxide::integration::JxlDecoder::new(std::io::Cursor::new(mem.bytes()))
                .map_err(|e| e.to_string())?;
            DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())
        }
        IMAGE_BITMAP if h.bits == 8 && h.colors == 3 => {
            RgbImage::from_raw(h.width as u32, h.height as u32, mem.bytes().to_vec())
                .map(DynamicImage::ImageRgb8)
                .ok_or_else(|| "libraw bitmap had the wrong size".into())
        }
        IMAGE_BITMAP if h.bits == 8 && h.colors == 1 => {
            image::GrayImage::from_raw(h.width as u32, h.height as u32, mem.bytes().to_vec())
                .map(DynamicImage::ImageLuma8)
                .ok_or_else(|| "libraw bitmap had the wrong size".into())
        }
        _ => Err("unsupported libraw output".into()),
    }
}
}
