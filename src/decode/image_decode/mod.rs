// SPDX-License-Identifier: MIT OR Apache-2.0

//! Decode images to RGBA8, or RAWs to half floats, and read their metadata.
//! macOS uses ImageIO for every format and CoreImage's `CIRAWFilter`
//! (`raw_filter.rs`) for the Loupe's RAW decodes. Other targets use the `image` crate and
//! `kamadak-exif` in `nonmac_decode.rs`, and `decode::rawler` for RAW.

#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;
use std::time::SystemTime;

#[cfg(target_os = "macos")]
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFNumberType, CFRetained, CFString, CGPoint, CGRect, CGSize,
};
#[cfg(target_os = "macos")]
use objc2_core_graphics::{CGContext, CGImage};
#[cfg(target_os = "macos")]
use objc2_image_io::{
    kCGImagePropertyExifAuxDictionary, kCGImagePropertyExifAuxSerialNumber,
    kCGImagePropertyExifBodySerialNumber, kCGImagePropertyExifDateTimeOriginal,
    kCGImagePropertyExifDictionary, kCGImagePropertyExifExposureBiasValue,
    kCGImagePropertyExifExposureTime, kCGImagePropertyExifFNumber, kCGImagePropertyExifFlash,
    kCGImagePropertyExifFocalLength, kCGImagePropertyExifISOSpeedRatings,
    kCGImagePropertyExifLensModel, kCGImagePropertyExifOffsetTime,
    kCGImagePropertyExifOffsetTimeOriginal, kCGImagePropertyExifSubsecTimeOriginal,
    kCGImagePropertyExifWhiteBalance, kCGImagePropertyGPSAltitude, kCGImagePropertyGPSAltitudeRef,
    kCGImagePropertyGPSDictionary, kCGImagePropertyGPSLatitude, kCGImagePropertyGPSLatitudeRef,
    kCGImagePropertyGPSLongitude, kCGImagePropertyGPSLongitudeRef, kCGImagePropertyIPTCByline,
    kCGImagePropertyIPTCCaptionAbstract, kCGImagePropertyIPTCCopyrightNotice,
    kCGImagePropertyIPTCDictionary, kCGImagePropertyIPTCKeywords, kCGImagePropertyIPTCObjectName,
    kCGImagePropertyOrientation, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
    kCGImagePropertyTIFFCopyright, kCGImagePropertyTIFFDateTime, kCGImagePropertyTIFFDictionary,
    kCGImagePropertyTIFFMake, kCGImagePropertyTIFFModel, CGImageSource,
};

#[cfg(target_os = "macos")]
use crate::decode::coregraphics;

/// Camera RAW extensions, which the `image` crate cannot decode.
const RAW_EXTS: &[&str] = &[
    "cr2", "cr3", "nef", "arw", "dng", "raf", "rw2", "orf", "pef", "srw",
];

/// Extensions we treat as images. Keep in sync with the UTIs in Info.plist.
const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "tiff", "tif", "bmp", "heic", "heif",
];

/// True for a file a folder listing shows as a photo, RAW or not.
pub fn is_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| IMAGE_EXTS.contains(&e.as_str()) || RAW_EXTS.contains(&e.as_str()))
}

/// True for camera RAW extensions.
pub fn is_raw_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| RAW_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// The non-mac decode and metadata functions, re-exported so callers use
/// `image_decode::decode` on every platform.
#[cfg(not(target_os = "macos"))]
mod nonmac_decode;
#[cfg(not(target_os = "macos"))]
pub use nonmac_decode::*;

/// Fit and orient for every non-mac JPEG, PNG and TIFF decode.
#[cfg(not(target_os = "macos"))]
mod fit;
#[cfg(not(target_os = "macos"))]
pub use fit::{decode_fit, decoded_grant_bytes, fit_decoded};

#[cfg(target_os = "macos")]
mod raw_filter;

/// How `DecodedImage::rgba` is laid out, and what its values mean. Most
/// decoders produce `Srgb8`. RAWs decode to half floats: on macOS
/// `raw_filter` gives `TonedF16` with Apple's tone curve or `LinearF16`
/// without it, and rawler's RAW develops off macOS give `LinearF16`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PixelFormat {
    /// sRGB-encoded RGBA8, 4 bytes per pixel.
    #[default]
    Srgb8,
    /// Scene-linear RGBA as `half::f16`, 8 bytes per pixel, alpha always
    /// one. It still needs a base curve, which `raw_shader.wgsl` and
    /// `develop::apply_raw_display` apply.
    LinearF16,
    /// Display-referred linear RGBA as `half::f16`, 8 bytes per pixel, alpha
    /// always one. Apple's tone curve is already applied, so it displays as
    /// `Srgb8` does, only with more depth.
    TonedF16,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Srgb8 => 4,
            PixelFormat::LinearF16 | PixelFormat::TonedF16 => 8,
        }
    }
}

#[lightwatch::track(manual_measured)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed, row-major pixels in `pixel_format`. For `Srgb8`, alpha
    /// is premultiplied on macOS (CoreGraphics output) and straight elsewhere
    /// (`image` crate output). Do not rely on alpha values matching across
    /// platforms.
    pub rgba: Vec<u8>,
    pub pixel_format: PixelFormat,
}

impl DecodedImage {
    /// The pixel buffer, for a later decode to fill rather than allocate
    /// its own; see `pixel_buffer`.
    pub fn into_pixels(mut self) -> Vec<u8> {
        std::mem::take(&mut self.rgba)
    }
}

/// A zeroed buffer of `len` bytes, made from `spare` when that is big
/// enough and not much bigger, else newly allocated. A slide show hands one
/// full decode's buffer to the next, so two full-size images are never
/// held at once. `spare` is dropped before any new allocation.
pub fn pixel_buffer(mut spare: Vec<u8>, len: usize) -> Vec<u8> {
    let cap = spare.capacity();
    if cap >= len && cap <= len.saturating_add(len / 4) {
        spare.clear();
        spare.resize(len, 0);
        return spare;
    }
    drop(spare);
    vec![0u8; len]
}

// The generated `Measured` would report `size_of::<Self>()`, about 40 bytes for
// an image whose pixels are megabytes. The census would then be a histogram of
// 40s and would answer nothing.
impl lightwatch::Measured for DecodedImage {
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.rgba.capacity()
    }
}

// CoreFoundation type IDs, used to check a value's type before casting it.
#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFGetTypeID(cf: *const c_void) -> core::ffi::c_ulong;
    // No arguments and no preconditions, so these are safe to call.
    safe fn CFNumberGetTypeID() -> core::ffi::c_ulong;
    safe fn CFStringGetTypeID() -> core::ffi::c_ulong;
    safe fn CFDictionaryGetTypeID() -> core::ffi::c_ulong;
    safe fn CFArrayGetTypeID() -> core::ffi::c_ulong;
}

/// Read an ImageIO property-key constant, which Rust sees as an extern static.
#[cfg(target_os = "macos")]
macro_rules! key {
    ($name:ident) => {
        // SAFETY: ImageIO's `kCGImageProperty*` keys are immutable CFString
        // constants that live for the whole process.
        unsafe { $name }
    };
}

/// File facts, camera, lens, exposure, capture date, and location for
/// display. Every platform's reader fills this one struct. Read from the file
/// each time and never stored in the folder store. Missing fields are `None`.
#[derive(Default)]
pub struct ImageMetadata {
    pub file_size: Option<u64>,
    /// Local wall-clock time of the file's last modification.
    pub modified: Option<CaptureDate>,
    /// Short format name from the extension, such as `JPEG` or `CR3`.
    pub format: Option<String>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    /// EXIF `BodySerialNumber`, else the auxiliary `SerialNumber`. Many
    /// cameras, Sony's among them, write neither.
    pub camera_serial: Option<String>,
    pub lens_model: Option<String>,
    pub f_number: Option<f64>,
    pub exposure_time: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length: Option<f64>,
    /// Exposure compensation in EV.
    pub exposure_bias: Option<f64>,
    pub flash: Option<Flash>,
    pub white_balance: Option<WhiteBalance>,
    pub gps: Option<Gps>,
    pub capture_date: Option<CaptureDate>,
    /// Full-resolution size in display orientation, as [`decode`] would
    /// return it. Read from the header without decoding, so the Loupe knows
    /// the true resolution while it still shows a preview.
    pub source_size: Option<(u32, u32)>,
    pub credits: Credits,
}

/// What people write into a photo about it, tidied for display.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credits {
    pub title: Option<String>,
    pub caption: Option<String>,
    pub keywords: Vec<String>,
    pub creators: Vec<String>,
    pub copyright: Option<String>,
}

/// The most of one text and of one list that is kept. A file can hold
/// megabytes, and the Info page lays all of it out.
const MAX_CREDIT_CHARS: usize = 2000;
const MAX_CREDIT_ITEMS: usize = 200;

impl Credits {
    /// Trim every text, drop the blank ones and cut the long ones.
    pub(crate) fn tidied(self) -> Credits {
        let tidy = |text: String| {
            let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
            (!text.is_empty()).then(|| text.chars().take(MAX_CREDIT_CHARS).collect::<String>())
        };
        let list = |texts: Vec<String>| {
            texts
                .into_iter()
                .filter_map(tidy)
                .take(MAX_CREDIT_ITEMS)
                .collect()
        };
        Credits {
            title: self.title.and_then(tidy),
            caption: self.caption.and_then(tidy),
            keywords: list(self.keywords),
            creators: list(self.creators),
            copyright: self.copyright.and_then(tidy),
        }
    }
}

/// What the Grid's sorts read from a photo's file and metadata. Each is
/// `None` when unreadable, and such photos sort last.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SortMeta {
    pub capture: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    /// Bytes on disk.
    pub size: Option<u64>,
    /// Exposure time in seconds.
    pub shutter: Option<f64>,
}

/// A wall-clock time for display. For a capture date this is the camera's
/// clock as recorded, since EXIF has no time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

/// `t` in the local time zone.
pub fn local_date(t: SystemTime) -> CaptureDate {
    use chrono::{Datelike, Timelike};
    let d: chrono::DateTime<chrono::Local> = t.into();
    CaptureDate {
        year: d.year(),
        month: d.month(),
        day: d.day(),
        hour: d.hour(),
        minute: d.minute(),
    }
}

/// Whether the flash fired. `None` when the camera has no flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flash {
    Fired,
    DidNotFire,
}

impl Flash {
    /// Bit 0 of the EXIF `Flash` bitfield is "fired" and bit 5 is "no flash
    /// function". The other bits describe the mode and return light.
    pub(crate) fn from_exif(bits: u32) -> Option<Flash> {
        if bits & 0x01 != 0 {
            Some(Flash::Fired)
        } else if bits & 0x20 != 0 {
            None
        } else {
            Some(Flash::DidNotFire)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteBalance {
    Auto,
    Manual,
}

impl WhiteBalance {
    /// EXIF `WhiteBalance`: 0 is auto and 1 is manual.
    pub(crate) fn from_exif(value: u32) -> Option<WhiteBalance> {
        match value {
            0 => Some(WhiteBalance::Auto),
            1 => Some(WhiteBalance::Manual),
            _ => None,
        }
    }
}

/// Signed decimal degrees: north and east are positive. Altitude in meters,
/// negative below sea level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gps {
    pub lat: f64,
    pub lon: f64,
    pub alt: Option<f64>,
}

impl Gps {
    /// EXIF stores unsigned magnitudes and puts the sign in the Ref tags:
    /// `S` and `W` are negative, and an altitude ref of 1 is below sea level.
    /// `None` for coordinates off the globe.
    pub(crate) fn from_exif(
        lat: f64,
        lat_ref: Option<&str>,
        lon: f64,
        lon_ref: Option<&str>,
        alt: Option<f64>,
        alt_below_sea_level: bool,
    ) -> Option<Gps> {
        let negative = |r: Option<&str>, neg: char| {
            r.and_then(|r| r.trim().chars().next())
                .is_some_and(|c| c.eq_ignore_ascii_case(&neg))
        };
        let lat = if negative(lat_ref, 'S') {
            -lat.abs()
        } else {
            lat.abs()
        };
        let lon = if negative(lon_ref, 'W') {
            -lon.abs()
        } else {
            lon.abs()
        };
        if !(lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0) {
            return None;
        }
        let alt = alt.filter(|a| a.is_finite()).map(|a| {
            if alt_below_sea_level {
                -a.abs()
            } else {
                a.abs()
            }
        });
        Some(Gps { lat, lon, alt })
    }
}

/// Short format name from the file extension, such as `JPEG` or `CR3`.
pub fn format_name(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_uppercase();
    Some(match ext.as_str() {
        "JPG" | "JPE" => "JPEG".to_string(),
        "TIF" => "TIFF".to_string(),
        _ => ext,
    })
}

/// Size, modified time, and format: the facts that come from the file
/// system rather than the image.
fn fill_file_facts(meta: &mut ImageMetadata, path: &Path) {
    meta.format = format_name(path);
    if let Ok(fs_meta) = std::fs::metadata(path) {
        meta.file_size = Some(fs_meta.len());
        meta.modified = fs_meta.modified().ok().map(local_date);
    }
}

/// Open `path` as an ImageIO `CGImageSource`.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn open_image_source(path: &Path) -> Result<CFRetained<CGImageSource>, String> {
    let url = coregraphics::file_url(path)?;

    // SAFETY: url is a valid CFURL and no options are passed.
    unsafe { CGImageSource::with_url(&url, None) }
        .ok_or_else(|| "ImageIO could not open file".into())
}

/// Whether macOS RAW decodes apply Apple's tone curve. The app owns the
/// setting and stores it here, since the lib can't read the app's prefs.
#[cfg(target_os = "macos")]
static APPLE_TONE_CURVE: AtomicBool = AtomicBool::new(true);

/// Turn Apple's tone curve on or off for RAW decodes from now on. Off, a RAW
/// decodes to `LinearF16`, which the browser build's base curve shows.
#[cfg(target_os = "macos")]
pub fn set_apple_tone_curve(on: bool) {
    APPLE_TONE_CURVE.store(on, Ordering::SeqCst);
}

/// The setting [`set_apple_tone_curve`] last stored; on by default.
#[cfg(target_os = "macos")]
pub fn apple_tone_curve() -> bool {
    APPLE_TONE_CURVE.load(Ordering::SeqCst)
}

/// Decode `path` upright, downscaled so neither side exceeds `max_dim`
/// (the GPU's max texture size, or `u32::MAX` for full resolution).
#[cfg(target_os = "macos")]
pub fn decode_for_export(path: &Path, max_dim: u32) -> Result<DecodedImage, String> {
    decode(path, max_dim)
}

#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn decode(path: &Path, max_dim: u32) -> Result<DecodedImage, String> {
    decode_reusing(path, max_dim, Vec::new())
}

/// [`decode`] into `spare`'s memory when it fits; see `pixel_buffer`.
#[cfg(target_os = "macos")]
pub fn decode_reusing(path: &Path, max_dim: u32, spare: Vec<u8>) -> Result<DecodedImage, String> {
    if is_raw_extension(path) {
        // The spare goes to CoreImage. Should it fail, ImageIO allocates.
        match raw_filter::decode(path, max_dim, apple_tone_curve(), spare) {
            Ok(img) => return Ok(img),
            Err(e) => eprintln!("[decode] {}: {e}; using ImageIO", path.display()),
        }
        return decode_imageio(path, max_dim, Vec::new());
    }
    decode_imageio(path, max_dim, spare)
}

/// [`decode`] through ImageIO, for every format.
#[cfg(target_os = "macos")]
fn decode_imageio(path: &Path, max_dim: u32, spare: Vec<u8>) -> Result<DecodedImage, String> {
    let source = open_image_source(path)?;

    // SAFETY: no options are passed; an index past the end returns NULL,
    // which objc2 maps to `None`.
    let image: CFRetained<CGImage> =
        unsafe { source.image_at_index(0, None) }.ok_or("ImageIO could not decode image")?;

    let src_w = CGImage::width(Some(&image)) as u32;
    let src_h = CGImage::height(Some(&image)) as u32;
    if src_w == 0 || src_h == 0 {
        return Err("decoded image has zero dimension".into());
    }

    let (w, h) = fit_within(src_w, src_h, max_dim);

    let decoded = cgimage_into_rgba(&image, w, h, spare)?;
    // `image_at_index` ignores EXIF orientation, so rotate here to match the
    // thumbnails, which ImageIO orients for us.
    Ok(apply_exif_orientation(decoded, read_orientation(&source)))
}

/// Validated fields of an EXIF datetime.
struct DateTimeParts {
    y: i64,
    mo: u32,
    da: u32,
    h: u64,
    mi: u64,
    /// Read only by the native burst clock; display stops at minutes.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "only the native burst clock reads it")
    )]
    se: u64,
}

/// Parse an EXIF datetime string (`"YYYY:MM:DD HH:MM:SS"`) into validated
/// components. Returns `None` for empty, zeroed, or malformed values.
fn parse_exif_datetime_parts(s: &str) -> Option<DateTimeParts> {
    let (date, time) = s.trim().split_once(' ')?;
    let mut d = date.split(':');
    let y: i64 = d.next()?.trim().parse().ok()?;
    let mo: u32 = d.next()?.parse().ok()?;
    let da: u32 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let h: u64 = t.next()?.parse().ok()?;
    let mi: u64 = t.next()?.parse().ok()?;
    let se: u64 = t.next()?.parse().ok()?;
    // EXIF writes a 4-digit year. Bounding it keeps `days_from_civil` from
    // overflowing on a tag like `99999999999999999:01:01`.
    if !(0..=9999).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&da)
        || h > 23
        || mi > 59
        || se > 60
    {
        return None;
    }
    Some(DateTimeParts {
        y,
        mo,
        da,
        h,
        mi,
        se,
    })
}

/// Parse an EXIF datetime as UTC. EXIF has no time zone, and burst grouping
/// only needs times to be consistent with each other.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_exif_datetime(s: &str) -> Option<SystemTime> {
    let p = parse_exif_datetime_parts(s)?;
    let secs = days_from_civil(p.y, p.mo, p.da) * 86_400 + (p.h * 3600 + p.mi * 60 + p.se) as i64;
    (secs >= 0).then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64))
}

/// `t` plus EXIF `SubSecTimeOriginal`, the digits after the decimal point
/// of `DateTimeOriginal`'s seconds: `"5"` is 500 ms and `"045"` is 45 ms.
/// Whole seconds can't tell a burst's frames apart. Anything but digits
/// leaves `t` as it is.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn with_subsec(t: SystemTime, subsec: Option<&str>) -> SystemTime {
    let Some(digits) = subsec
        .map(str::trim)
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    else {
        return t;
    };
    let nanos = digits
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(9)
        .fold(0u32, |n, b| n * 10 + u32::from(b - b'0'));
    t + Duration::from_nanos(u64::from(nanos))
}

pub(crate) fn parse_exif_datetime_display(s: &str) -> Option<CaptureDate> {
    let p = parse_exif_datetime_parts(s)?;
    Some(CaptureDate {
        year: p.y as i32,
        month: p.mo,
        day: p.da,
        hour: p.h as u32,
        minute: p.mi as u32,
    })
}

/// Days since the Unix epoch for a Gregorian date (Howard Hinnant's
/// `days_from_civil`). Expects `m` in 1..=12 and `d` in 1..=31.
#[cfg(not(target_arch = "wasm32"))]
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400; // [0, 399]
    let (m, d) = (m as i64, d as i64);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// When a photo was taken, as its EXIF recorded it, so an export can carry the
/// date forward and an upload can send the right instant.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureStamp {
    /// `YYYY:MM:DD HH:MM:SS` on the camera's clock.
    pub local: String,
    /// `+HH:MM` or `-HH:MM` from `OffsetTimeOriginal`, when the camera
    /// recorded one.
    pub offset: Option<String>,
}

impl CaptureStamp {
    /// Validates both fields, so a malformed tag is dropped rather than
    /// written into an export.
    pub fn new(local: &str, offset: Option<&str>) -> Option<Self> {
        let local = local.trim();
        parse_exif_datetime_parts(local)?;
        Some(Self {
            local: local.to_string(),
            offset: offset
                .map(str::trim)
                .filter(|o| offset_seconds(o).is_some())
                .map(str::to_string),
        })
    }

    /// The moment this names. Needs the offset: a camera clock reading
    /// without one could be in any time zone. Only uploads need it, and the
    /// browser can't upload.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn instant(&self) -> Option<SystemTime> {
        let as_if_utc = parse_exif_datetime(&self.local)?;
        let offset = offset_seconds(self.offset.as_deref()?)?;
        if offset >= 0 {
            as_if_utc.checked_sub(Duration::from_secs(offset as u64))
        } else {
            as_if_utc.checked_add(Duration::from_secs(offset.unsigned_abs()))
        }
    }
}

/// Seconds east of UTC for an EXIF offset such as `+09:00` or `-05:30`.
fn offset_seconds(s: &str) -> Option<i64> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    // `then`, not `then_some`: the product must not be computed for an
    // out-of-range `h`, where it overflows.
    (h <= 14 && m < 60 && rest.len() == 5).then(|| sign * (h * 3600 + m * 60))
}

/// What the Grid's sorts and burst grouping read from `path`. The capture
/// time comes from EXIF or TIFF, else the file's mtime so grouping always
/// has something to sort by.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn sort_meta(path: &Path) -> SortMeta {
    let stat = std::fs::metadata(path).ok();
    let modified = stat.as_ref().and_then(|m| m.modified().ok());
    let (capture, shutter) = open_image_source(path)
        .ok()
        .map(|source| (read_capture_time(&source), read_exposure_time(&source)))
        .unwrap_or_default();
    SortMeta {
        capture: capture.or(modified),
        modified,
        size: stat.map(|m| m.len()),
        shutter,
    }
}

/// EXIF `ExposureTime` in seconds.
#[cfg(target_os = "macos")]
fn read_exposure_time(source: &CGImageSource) -> Option<f64> {
    // SAFETY: index 0 exists and no options are passed.
    let props = unsafe { source.properties_at_index(0, None) }?;
    let exif = dict_dictionary(&props, key!(kCGImagePropertyExifDictionary))?;
    dict_f64(exif, key!(kCGImagePropertyExifExposureTime)).filter(|t| t.is_finite() && *t > 0.0)
}

/// EXIF `DateTimeOriginal`, else TIFF `DateTime`.
#[cfg(target_os = "macos")]
fn read_capture_time(source: &CGImageSource) -> Option<SystemTime> {
    // SAFETY: index 0 exists and no options are passed.
    let props = unsafe { source.properties_at_index(0, None) }?;

    if let Some(exif) = dict_dictionary(&props, key!(kCGImagePropertyExifDictionary)) {
        if let Some(t) = dict_string(exif, key!(kCGImagePropertyExifDateTimeOriginal))
            .and_then(|s| parse_exif_datetime(&s))
        {
            let subsec = dict_string(exif, key!(kCGImagePropertyExifSubsecTimeOriginal));
            return Some(with_subsec(t, subsec.as_deref()));
        }
    }

    dict_dictionary(&props, key!(kCGImagePropertyTIFFDictionary))
        .and_then(|tiff| dict_string(tiff, key!(kCGImagePropertyTIFFDateTime)))
        .and_then(|s| parse_exif_datetime(&s))
}

/// EXIF `DateTimeOriginal` with `OffsetTimeOriginal`, else TIFF `DateTime`
/// with `OffsetTime`. No mtime fallback: an export's EXIF should only claim a
/// date the camera recorded.
#[cfg(target_os = "macos")]
pub fn capture_stamp(path: &Path) -> Option<CaptureStamp> {
    let source = open_image_source(path).ok()?;
    // SAFETY: index 0 exists and no options are passed.
    let props = unsafe { source.properties_at_index(0, None) }?;
    let exif = dict_dictionary(&props, key!(kCGImagePropertyExifDictionary));
    let exif_str = |key| exif.and_then(|e| dict_string(e, key));
    if let Some(stamp) = exif_str(key!(kCGImagePropertyExifDateTimeOriginal)).and_then(|t| {
        CaptureStamp::new(
            &t,
            exif_str(key!(kCGImagePropertyExifOffsetTimeOriginal)).as_deref(),
        )
    }) {
        return Some(stamp);
    }
    let t = dict_dictionary(&props, key!(kCGImagePropertyTIFFDictionary))
        .and_then(|tiff| dict_string(tiff, key!(kCGImagePropertyTIFFDateTime)))?;
    CaptureStamp::new(
        &t,
        exif_str(key!(kCGImagePropertyExifOffsetTime)).as_deref(),
    )
}

/// Like `read_capture_time`, but for display. No mtime fallback, because an
/// mtime is not a capture date and should not be shown as one.
#[cfg(target_os = "macos")]
fn read_capture_date(source: &CGImageSource) -> Option<CaptureDate> {
    // SAFETY: no options are passed; a missing index returns NULL, mapped to `None`.
    let props = unsafe { source.properties_at_index(0, None) }?;

    if let Some(exif) = dict_dictionary(&props, key!(kCGImagePropertyExifDictionary)) {
        if let Some(d) = dict_string(exif, key!(kCGImagePropertyExifDateTimeOriginal))
            .and_then(|s| parse_exif_datetime_display(&s))
        {
            return Some(d);
        }
    }

    dict_dictionary(&props, key!(kCGImagePropertyTIFFDictionary))
        .and_then(|tiff| dict_string(tiff, key!(kCGImagePropertyTIFFDateTime)))
        .and_then(|s| parse_exif_datetime_display(&s))
}

/// Metadata for `path`. An unreadable file gives all `None`.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn read_metadata(path: &Path) -> ImageMetadata {
    let mut meta = ImageMetadata::default();
    fill_file_facts(&mut meta, path);
    let Ok(source) = open_image_source(path) else {
        return meta;
    };
    meta.capture_date = read_capture_date(&source);

    // SAFETY: no options are passed; a missing index returns NULL, mapped to `None`.
    let Some(props) = (unsafe { source.properties_at_index(0, None) }) else {
        return meta;
    };

    if let Some(tiff) = dict_dictionary(&props, key!(kCGImagePropertyTIFFDictionary)) {
        meta.camera_make = dict_string(tiff, key!(kCGImagePropertyTIFFMake));
        meta.camera_model = dict_string(tiff, key!(kCGImagePropertyTIFFModel));
    }

    // Swap to display orientation for EXIF 5..=8, matching `decode`.
    if let (Some(w), Some(h)) = (
        dict_f64(&props, key!(kCGImagePropertyPixelWidth)),
        dict_f64(&props, key!(kCGImagePropertyPixelHeight)),
    ) {
        if w > 0.0 && h > 0.0 {
            let (w, h) = (w as u32, h as u32);
            meta.source_size = Some(if matches!(read_orientation(&source), 5..=8) {
                (h, w)
            } else {
                (w, h)
            });
        }
    }

    if let Some(exif) = dict_dictionary(&props, key!(kCGImagePropertyExifDictionary)) {
        meta.lens_model = dict_string(exif, key!(kCGImagePropertyExifLensModel));
        meta.camera_serial = dict_string(exif, key!(kCGImagePropertyExifBodySerialNumber));
        meta.f_number = dict_f64(exif, key!(kCGImagePropertyExifFNumber));
        meta.exposure_time = dict_f64(exif, key!(kCGImagePropertyExifExposureTime));
        meta.focal_length = dict_f64(exif, key!(kCGImagePropertyExifFocalLength));
        meta.iso = dict_first_u32(exif, key!(kCGImagePropertyExifISOSpeedRatings));
        meta.exposure_bias = dict_f64(exif, key!(kCGImagePropertyExifExposureBiasValue));
        meta.flash = dict_f64(exif, key!(kCGImagePropertyExifFlash))
            .and_then(|v| Flash::from_exif(v as u32));
        meta.white_balance = dict_f64(exif, key!(kCGImagePropertyExifWhiteBalance))
            .and_then(|v| WhiteBalance::from_exif(v as u32));
    }
    if meta.camera_serial.is_none() {
        meta.camera_serial = dict_dictionary(&props, key!(kCGImagePropertyExifAuxDictionary))
            .and_then(|aux| dict_string(aux, key!(kCGImagePropertyExifAuxSerialNumber)));
    }

    if let Some(gps) = dict_dictionary(&props, key!(kCGImagePropertyGPSDictionary)) {
        if let (Some(lat), Some(lon)) = (
            dict_f64(gps, key!(kCGImagePropertyGPSLatitude)),
            dict_f64(gps, key!(kCGImagePropertyGPSLongitude)),
        ) {
            meta.gps = Gps::from_exif(
                lat,
                dict_string(gps, key!(kCGImagePropertyGPSLatitudeRef)).as_deref(),
                lon,
                dict_string(gps, key!(kCGImagePropertyGPSLongitudeRef)).as_deref(),
                dict_f64(gps, key!(kCGImagePropertyGPSAltitude)),
                dict_f64(gps, key!(kCGImagePropertyGPSAltitudeRef)) == Some(1.0),
            );
        }
    }
    meta.credits = read_credits(&source, &props);

    meta
}

/// ImageIO puts what XMP, IPTC and EXIF say under the IPTC keys, whichever
/// the file has. EXIF's `Copyright` stays with TIFF, and its `Artist` is in
/// neither, only in the metadata tree.
#[cfg(target_os = "macos")]
fn read_credits(source: &CGImageSource, props: &CFDictionary) -> Credits {
    let iptc = dict_dictionary(props, key!(kCGImagePropertyIPTCDictionary));
    let text = |key| iptc.and_then(|d| dict_string(d, key));
    let list = |key| iptc.map(|d| dict_strings(d, key)).unwrap_or_default();
    let mut creators = list(key!(kCGImagePropertyIPTCByline));
    if creators.is_empty() {
        // SAFETY: no options are passed; a missing index returns NULL, mapped to `None`.
        let tree = unsafe { source.metadata_at_index(0, None) };
        let path = CFString::from_static_str("dc:creator[0]");
        // SAFETY: `tree` is a live metadata tree, there is no parent tag, and
        // `path` is a valid CFString. A missing tag returns NULL, mapped to `None`.
        let artist = tree.and_then(|t| unsafe { t.string_value_with_path(None, &path) });
        creators.extend(artist.map(|a| a.to_string()));
    }
    Credits {
        title: text(key!(kCGImagePropertyIPTCObjectName)),
        caption: text(key!(kCGImagePropertyIPTCCaptionAbstract)),
        keywords: list(key!(kCGImagePropertyIPTCKeywords)),
        creators,
        copyright: text(key!(kCGImagePropertyIPTCCopyrightNotice)).or_else(|| {
            dict_dictionary(props, key!(kCGImagePropertyTIFFDictionary))
                .and_then(|tiff| dict_string(tiff, key!(kCGImagePropertyTIFFCopyright)))
        }),
    }
    .tidied()
}

/// Borrowed pointer to the value for `key`, unchecked. Null if absent.
#[cfg(target_os = "macos")]
fn dict_raw(dict: &CFDictionary, key: &CFString) -> *const c_void {
    // SAFETY: `key` is a valid CFString.
    unsafe { dict.value(key as *const CFString as *const c_void) }
}

/// String value for `key`. This and the helpers below check the CF type
/// before casting, because a crafted file can store any type under any key.
#[cfg(target_os = "macos")]
fn dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
    string_value(dict_raw(dict, key))
}

#[cfg(target_os = "macos")]
fn string_value(ptr: *const c_void) -> Option<String> {
    // SAFETY: non-null, and callers pass a live CF object borrowed from a
    // dictionary or array they hold.
    if ptr.is_null() || unsafe { CFGetTypeID(ptr) } != CFStringGetTypeID() {
        return None;
    }
    // SAFETY: confirmed the value is a CFString.
    Some(unsafe { &*(ptr as *const CFString) }.to_string())
}

/// The strings in the array under `key`, or the one string some files have.
#[cfg(target_os = "macos")]
fn dict_strings(dict: &CFDictionary, key: &CFString) -> Vec<String> {
    let ptr = dict_raw(dict, key);
    // SAFETY: non-null, and a live CF object owned by `dict`.
    if ptr.is_null() || unsafe { CFGetTypeID(ptr) } != CFArrayGetTypeID() {
        return string_value(ptr).into_iter().collect();
    }
    // SAFETY: confirmed the value is a CFArray.
    let array = unsafe { &*(ptr as *const CFArray) };
    (0..array.count())
        .take(MAX_CREDIT_ITEMS)
        // SAFETY: the index is below `count`.
        .filter_map(|i| string_value(unsafe { array.value_at_index(i) }))
        .collect()
}

#[cfg(target_os = "macos")]
fn dict_dictionary<'a>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a CFDictionary> {
    let ptr = dict_raw(dict, key);
    // SAFETY: non-null, and a live CF object owned by `dict`.
    if ptr.is_null() || unsafe { CFGetTypeID(ptr) } != CFDictionaryGetTypeID() {
        return None;
    }
    // SAFETY: confirmed the value is a CFDictionary.
    Some(unsafe { &*(ptr as *const CFDictionary) })
}

#[cfg(target_os = "macos")]
fn number_f64(ptr: *const c_void) -> Option<f64> {
    // SAFETY: non-null, and callers pass a live CF object borrowed from a
    // dictionary or array they hold.
    if ptr.is_null() || unsafe { CFGetTypeID(ptr) } != CFNumberGetTypeID() {
        return None;
    }
    // SAFETY: confirmed the value is a CFNumber.
    let number = unsafe { &*(ptr as *const CFNumber) };
    let mut out: f64 = 0.0;
    // SAFETY: `Float64Type` writes exactly one f64 into `out`.
    let ok = unsafe {
        number.value(
            CFNumberType::Float64Type,
            &mut out as *mut f64 as *mut c_void,
        )
    };
    ok.then_some(out)
}

#[cfg(target_os = "macos")]
fn dict_f64(dict: &CFDictionary, key: &CFString) -> Option<f64> {
    number_f64(dict_raw(dict, key))
}

/// First number under `key`. EXIF stores some values, like ISOSpeedRatings,
/// as an array of numbers, but some files store a bare number.
#[cfg(target_os = "macos")]
fn dict_first_u32(dict: &CFDictionary, key: &CFString) -> Option<u32> {
    let ptr = dict_raw(dict, key);
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null, and a live CF object owned by `dict`.
    let type_id = unsafe { CFGetTypeID(ptr) };
    if type_id == CFNumberGetTypeID() {
        return number_f64(ptr).map(|v| v as u32);
    }
    if type_id == CFArrayGetTypeID() {
        // SAFETY: confirmed the value is a CFArray.
        let array = unsafe { &*(ptr as *const CFArray) };
        if array.count() == 0 {
            return None;
        }
        // SAFETY: count is non-zero, so index 0 is in bounds.
        let first = unsafe { array.value_at_index(0) };
        return number_f64(first).map(|v| v as u32);
    }
    None
}

/// Stored pixel size, before EXIF orientation, read without decoding. Swap
/// the axes for orientations `5..=8` to get the display size.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn pixel_size(path: &Path) -> Option<(u32, u32)> {
    let source = open_image_source(path).ok()?;
    // SAFETY: index 0 exists for any image the source opened.
    let props = unsafe { source.properties_at_index(0, None) }?;
    let w = dict_f64(&props, key!(kCGImagePropertyPixelWidth))?;
    let h = dict_f64(&props, key!(kCGImagePropertyPixelHeight))?;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((w as u32, h as u32))
}

/// EXIF orientation `1..=8` of `path`, `1` when absent. [`decode`] already
/// applies it, and so does Vision when handed a file. Use it to turn a stored
/// pixel size into the upright display size (see `facequality::upright_size`),
/// not to re-rotate anything Vision already returned upright.
#[cfg(target_os = "macos")]
pub fn orientation_of(path: &Path) -> u8 {
    open_image_source(path)
        .map(|source| read_orientation(&source))
        .unwrap_or(1)
}

/// EXIF orientation `1..=8`, or `1` when absent or invalid.
#[cfg(target_os = "macos")]
fn read_orientation(source: &CGImageSource) -> u8 {
    // SAFETY: index 0 exists and no options are passed.
    let Some(props) = (unsafe { source.properties_at_index(0, None) }) else {
        return 1;
    };
    // SAFETY: the key is a valid CFString. The result is borrowed or null.
    let ptr =
        unsafe { props.value(kCGImagePropertyOrientation as *const CFString as *const c_void) };
    if ptr.is_null() {
        return 1;
    }
    // A crafted file can store any CF type here, and reading a non-CFNumber
    // as one is UB.
    // SAFETY: non-null, and a live CF object owned by `props`.
    if unsafe { CFGetTypeID(ptr) } != CFNumberGetTypeID() {
        return 1;
    }
    // SAFETY: the type check above confirmed a CFNumber.
    let number = unsafe { &*(ptr as *const CFNumber) };
    let mut out: i32 = 0;
    // SAFETY: `SInt32Type` writes exactly one i32 into `out`.
    let ok = unsafe {
        number.value(
            CFNumberType::SInt32Type,
            &mut out as *mut i32 as *mut c_void,
        )
    };
    if ok && (1..=8).contains(&out) {
        out as u8
    } else {
        1
    }
}

/// Rotate or mirror pixels upright for EXIF orientation `1..=8`, moving each
/// pixel whole in any `PixelFormat`. Orientations `5..=8` swap width and
/// height. An image whose buffer is short of its size comes back unchanged.
#[hotpath::measure]
pub fn apply_exif_orientation(img: DecodedImage, orientation: u8) -> DecodedImage {
    if orientation <= 1 {
        return img;
    }
    let bpp = img.pixel_format.bytes_per_pixel();
    let (w, h) = (img.width as usize, img.height as usize);
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(bpp)) else {
        return img;
    };
    let Some(src) = img.rgba.get(..len) else {
        return img;
    };
    let swaps = matches!(orientation, 5..=8);
    let (nw, nh) = if swaps { (h, w) } else { (w, h) };
    let mut dst = vec![0u8; len];
    for (d, out) in dst.chunks_exact_mut(bpp).enumerate() {
        let (xo, yo) = (d % nw, d / nw);
        let (xs, ys) = match orientation {
            2 => (w - 1 - xo, yo),         // mirror horizontal
            3 => (w - 1 - xo, h - 1 - yo), // rotate 180
            4 => (xo, h - 1 - yo),         // mirror vertical
            5 => (yo, xo),                 // transpose
            6 => (yo, h - 1 - xo),         // rotate 90° CW
            7 => (w - 1 - yo, h - 1 - xo), // transverse
            _ => (w - 1 - yo, xo),         // 8: rotate 270° CW
        };
        let s = (ys * w + xs) * bpp;
        if let Some(px) = src.get(s..s + bpp) {
            out.copy_from_slice(px);
        }
    }
    DecodedImage::new_tracked(DecodedImageFields {
        width: nw as u32,
        height: nh as u32,
        rgba: dst,
        pixel_format: img.pixel_format,
    })
}

/// Draw `image` scaled to `target_w` x `target_h` and return premultiplied
/// sRGB RGBA8 pixels.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn cgimage_to_rgba(
    image: &CGImage,
    target_w: u32,
    target_h: u32,
) -> Result<DecodedImage, String> {
    cgimage_into_rgba(image, target_w, target_h, Vec::new())
}

/// [`cgimage_to_rgba`] into `spare`'s memory when it fits.
#[cfg(target_os = "macos")]
fn cgimage_into_rgba(
    image: &CGImage,
    target_w: u32,
    target_h: u32,
    spare: Vec<u8>,
) -> Result<DecodedImage, String> {
    if target_w == 0 || target_h == 0 {
        return Err("target dimensions must be non-zero".into());
    }
    check_decode_size(target_w, target_h)?;

    let bytes_per_row = (target_w as usize) * 4;
    let mut buffer = pixel_buffer(spare, bytes_per_row * (target_h as usize));

    // SAFETY: buffer holds target_w * target_h * 4 bytes and outlives `ctx`.
    let ctx = unsafe {
        coregraphics::srgb_bitmap_context(
            buffer.as_mut_ptr() as *mut c_void,
            target_w,
            target_h,
            bytes_per_row,
        )?
    };

    let rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: target_w as f64,
            height: target_h as f64,
        },
    };
    CGContext::draw_image(Some(&ctx), rect, Some(image));

    Ok(DecodedImage::new_tracked(DecodedImageFields {
        width: target_w,
        height: target_h,
        rgba: buffer,
        pixel_format: PixelFormat::Srgb8,
    }))
}

/// The most pixels any decode allocates: 500 MP, 2 GB as RGBA8. That is above
/// every camera and most stitched panoramas, and low enough that `w * h * 8`
/// fits in a u32, so pixel index math never wraps. The size comes from the
/// file's header, and a tiny crafted file can claim 65535x65535.
pub(crate) const MAX_DECODE_PIXELS: u64 = 500_000_000;

pub(crate) fn check_decode_size(w: u32, h: u32) -> Result<(), String> {
    if w as u64 * h as u64 > MAX_DECODE_PIXELS {
        return Err(format!(
            "{w}x{h} is over the {} megapixel limit",
            MAX_DECODE_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

/// Scale `(w, h)` down, keeping aspect ratio, so neither side exceeds
/// `max_dim`.
pub fn fit_within(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w <= max_dim && h <= max_dim {
        return (w, h);
    }
    let scale = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let nw = ((w as f64 * scale).floor() as u32).max(1).min(max_dim);
    let nh = ((h as f64 * scale).floor() as u32).max(1).min(max_dim);
    (nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_buffer_that_fits_is_filled_instead_of_allocating() {
        let spare = vec![7u8; 1000];
        let at = spare.as_ptr();
        let buf = pixel_buffer(spare, 900);
        assert_eq!(buf.as_ptr(), at, "the same memory");
        assert_eq!(buf.len(), 900);
        assert!(buf.iter().all(|&b| b == 0), "zeroed");
    }

    #[test]
    fn a_spare_buffer_too_small_or_far_too_big_is_not_used() {
        assert_eq!(pixel_buffer(vec![1u8; 10], 20), vec![0u8; 20]);
        let big = pixel_buffer(vec![1u8; 1000], 100);
        assert_eq!(big.len(), 100);
        assert!(
            big.capacity() < 1000,
            "a small photo doesn't keep a big buffer"
        );
    }

    #[test]
    fn the_decode_budget_admits_big_panoramas_and_refuses_bombs() {
        assert!(check_decode_size(20_000, 25_000).is_ok());
        assert!(check_decode_size(65_535, 65_535).is_err());
        assert!(check_decode_size(u32::MAX, 1).is_err());
        assert!(MAX_DECODE_PIXELS * 8 <= u32::MAX as u64);
    }

    /// ImageIO itself refuses a tiny file that claims a huge size, so the
    /// budget is checked here, where the pixel buffer is allocated.
    // decode_probe mounts this file without `image_encode`.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_bitmap_draw_refuses_a_size_over_budget_before_allocating() {
        let path = std::env::temp_dir().join(format!("lp-budget-{}.jpg", std::process::id()));
        crate::decode::image_encode::encode_jpeg(
            &path,
            16,
            16,
            &[128u8; 16 * 16 * 4],
            crate::decode::image_encode::JpegQuality::Export,
        )
        .unwrap();
        let source = open_image_source(&path).unwrap();
        // SAFETY: no options are passed; a missing index returns `None`.
        let image = unsafe { source.image_at_index(0, None) }.unwrap();
        let _ = std::fs::remove_file(&path);

        let err = cgimage_to_rgba(&image, 25_000, 25_000)
            .err()
            .expect("625 megapixels is over budget");
        assert!(err.contains("megapixel limit"), "{err}");
        assert!(cgimage_to_rgba(&image, 64, 64).is_ok());
    }

    // 997 and 331 are deliberately unrelated. Every construction of this type
    // now routes its two adjacent `u32` dimensions through `DecodedImageFields`,
    // and a square or a round number would let a transposed pair pass.
    #[test]
    fn width_and_height_land_in_their_own_fields() {
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 997,
            height: 331,
            rgba: vec![9; 997 * 331 * 4],
            pixel_format: PixelFormat::Srgb8,
        });
        assert_eq!((img.width, img.height), (997, 331));

        // Orientation 6 swaps them, so this pins the constructor inside
        // `apply_exif_orientation` too.
        let rotated = apply_exif_orientation(img, 6);
        assert_eq!((rotated.width, rotated.height), (331, 997));
        assert_eq!(rotated.rgba.len(), 997 * 331 * 4);
    }

    #[test]
    fn a_capture_stamp_names_an_instant_only_with_its_offset() {
        let tokyo = CaptureStamp::new("2024:06:01 18:00:00", Some("+09:00")).unwrap();
        let utc = parse_exif_datetime("2024:06:01 09:00:00").unwrap();
        assert_eq!(tokyo.instant(), Some(utc));

        let pacific = CaptureStamp::new("2024:06:01 02:00:00", Some("-07:00")).unwrap();
        assert_eq!(pacific.instant(), Some(utc));

        let bare = CaptureStamp::new("2024:06:01 18:00:00", None).unwrap();
        assert_eq!(bare.instant(), None, "a bare clock time could be any zone");
    }

    #[test]
    fn malformed_capture_tags_are_dropped() {
        assert_eq!(CaptureStamp::new("0000:00:00 00:00:00", None), None);
        let stamp = CaptureStamp::new(" 2024:06:01 18:00:00 ", Some("+9")).unwrap();
        assert_eq!(stamp.local, "2024:06:01 18:00:00");
        assert_eq!(stamp.offset, None, "an offset that isn't ±HH:MM is dropped");
    }

    #[test]
    fn parse_exif_datetime_unix_epoch_anchor() {
        assert_eq!(
            parse_exif_datetime("1970:01:01 00:00:00"),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert_eq!(
            parse_exif_datetime("1970:01:02 00:00:00"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(86_400))
        );
    }

    #[test]
    fn parse_exif_datetime_relative_diffs() {
        let a = parse_exif_datetime("2026:07:15 08:30:00").unwrap();
        let b = parse_exif_datetime("2026:07:15 08:30:05").unwrap();
        assert_eq!(b.duration_since(a).unwrap(), Duration::from_secs(5));

        let d0 = parse_exif_datetime("2026:07:15 08:30:00").unwrap();
        let d1 = parse_exif_datetime("2026:07:16 08:30:00").unwrap();
        assert_eq!(d1.duration_since(d0).unwrap(), Duration::from_secs(86_400));
    }

    #[test]
    fn subsec_digits_are_a_decimal_fraction_of_the_second() {
        let t = parse_exif_datetime("2026:07:15 08:30:00").unwrap();
        let ms = |s| with_subsec(t, s).duration_since(t).unwrap().as_millis();
        assert_eq!(ms(Some("5")), 500);
        assert_eq!(ms(Some("045")), 45);
        assert_eq!(ms(Some(" 12 ")), 120);
        assert_eq!(ms(Some("1234567891")), 123);
        assert_eq!(ms(None), 0);
        assert_eq!(ms(Some("")), 0);
        assert_eq!(ms(Some("1a")), 0);
    }

    #[test]
    fn parse_exif_datetime_handles_leap_year() {
        let feb28 = parse_exif_datetime("2024:02:28 00:00:00").unwrap();
        let mar01 = parse_exif_datetime("2024:03:01 00:00:00").unwrap();
        assert_eq!(
            mar01.duration_since(feb28).unwrap(),
            Duration::from_secs(2 * 86_400)
        );
    }

    #[test]
    fn parse_exif_datetime_rejects_malformed() {
        assert_eq!(parse_exif_datetime(""), None);
        assert_eq!(parse_exif_datetime("0000:00:00 00:00:00"), None); // zeroed / unset
        assert_eq!(parse_exif_datetime("2026:13:01 00:00:00"), None); // bad month
        assert_eq!(parse_exif_datetime("garbage"), None);
        assert_eq!(parse_exif_datetime("2026:07:15"), None); // no time part
    }

    #[test]
    fn an_out_of_range_exif_year_or_offset_is_rejected_without_overflow() {
        let huge_year = "9223372036854775807:01:01 00:00:00";
        assert_eq!(parse_exif_datetime(huge_year), None);
        assert_eq!(
            parse_exif_datetime("-9223372036854775808:01:01 00:00:00"),
            None
        );
        assert_eq!(parse_exif_datetime_display(huge_year), None);
        assert!(parse_exif_datetime("9999:12:31 23:59:59").is_some());

        assert_eq!(offset_seconds("+9223372036854775807:00"), None);
        assert_eq!(offset_seconds("-99999999999999:00"), None);
        let stamp = CaptureStamp::new("2024:02:29 13:05:09", Some("+9223372036854775807:00"));
        assert_eq!(stamp.and_then(|s| s.offset), None);
    }

    /// Needs a solid-color image at /tmp/iv-test/a.png. Skips when it is
    /// missing.
    #[test]
    fn decodes_known_image_to_nonblank_rgba() {
        let path = Path::new("/tmp/iv-test/a.png");
        if !path.exists() {
            eprintln!("skipping: {} not present", path.display());
            return;
        }
        let img = decode(path, 16384).expect("decode should succeed");
        assert!(img.width > 0 && img.height > 0, "non-zero dimensions");
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        // All-zero RGB would mean nothing was drawn.
        let any_color = img
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] | p[1] | p[2] != 0);
        let opaque = img.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        assert!(any_color, "decoded pixels are all black -> draw failed");
        assert!(opaque, "expected opaque alpha for a solid-color image");
    }

    #[test]
    fn flash_reads_the_fired_bit_and_hides_cameras_without_one() {
        assert_eq!(Flash::from_exif(0x00), Some(Flash::DidNotFire));
        assert_eq!(Flash::from_exif(0x01), Some(Flash::Fired));
        // Auto mode, fired, return light detected.
        assert_eq!(Flash::from_exif(0x1F), Some(Flash::Fired));
        // Compulsory off and auto did-not-fire both set mode bits only.
        assert_eq!(Flash::from_exif(0x10), Some(Flash::DidNotFire));
        assert_eq!(Flash::from_exif(0x18), Some(Flash::DidNotFire));
        assert_eq!(Flash::from_exif(0x20), None, "no flash function");
    }

    #[test]
    fn white_balance_maps_auto_and_manual_only() {
        assert_eq!(WhiteBalance::from_exif(0), Some(WhiteBalance::Auto));
        assert_eq!(WhiteBalance::from_exif(1), Some(WhiteBalance::Manual));
        assert_eq!(WhiteBalance::from_exif(2), None);
    }

    #[test]
    fn gps_applies_the_hemisphere_and_sea_level_refs() {
        let north_east = Gps::from_exif(37.5, Some("N"), 122.25, Some("E"), Some(12.0), false);
        assert_eq!(
            north_east,
            Some(Gps {
                lat: 37.5,
                lon: 122.25,
                alt: Some(12.0)
            })
        );
        let south_west = Gps::from_exif(33.9, Some("S"), 151.2, Some("w"), Some(30.0), true);
        assert_eq!(
            south_west,
            Some(Gps {
                lat: -33.9,
                lon: -151.2,
                alt: Some(-30.0)
            })
        );
        let no_refs = Gps::from_exif(1.0, None, 2.0, None, None, false).unwrap();
        assert_eq!((no_refs.lat, no_refs.lon, no_refs.alt), (1.0, 2.0, None));
    }

    #[test]
    fn gps_rejects_coordinates_off_the_globe() {
        assert_eq!(
            Gps::from_exif(91.0, Some("N"), 0.0, Some("E"), None, false),
            None
        );
        assert_eq!(
            Gps::from_exif(0.0, Some("N"), 181.0, Some("E"), None, false),
            None
        );
        assert_eq!(Gps::from_exif(f64::NAN, None, 0.0, None, None, false), None);
    }

    #[test]
    fn format_name_normalizes_common_extensions() {
        assert_eq!(
            format_name(Path::new("a/IMG_1.jpg")).as_deref(),
            Some("JPEG")
        );
        assert_eq!(format_name(Path::new("b.tif")).as_deref(), Some("TIFF"));
        assert_eq!(format_name(Path::new("c.cr3")).as_deref(), Some("CR3"));
        assert_eq!(format_name(Path::new("noext")), None);
    }

    fn px(v: u8) -> [u8; 4] {
        [v, v, v, 255]
    }

    #[test]
    fn orientation_1_is_identity() {
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 1,
            rgba: [px(10), px(20)].concat(),
            pixel_format: PixelFormat::Srgb8,
        });
        let out = apply_exif_orientation(img, 1);
        assert_eq!((out.width, out.height), (2, 1));
        assert_eq!(&out.rgba[0..4], &px(10));
        assert_eq!(&out.rgba[4..8], &px(20));
    }

    #[test]
    fn orientation_6_rotates_90cw_and_swaps_dims() {
        // 2x1 [A, B] rotated 90° CW is a 1x2 column, A over B.
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 1,
            rgba: [px(10), px(20)].concat(),
            pixel_format: PixelFormat::Srgb8,
        });
        let out = apply_exif_orientation(img, 6);
        assert_eq!((out.width, out.height), (1, 2));
        assert_eq!(&out.rgba[0..4], &px(10)); // top
        assert_eq!(&out.rgba[4..8], &px(20)); // bottom
    }

    #[test]
    fn orientation_8_rotates_270cw() {
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 1,
            rgba: [px(10), px(20)].concat(),
            pixel_format: PixelFormat::Srgb8,
        });
        let cw = apply_exif_orientation(img, 6);
        let back = apply_exif_orientation(cw, 8);
        assert_eq!((back.width, back.height), (2, 1));
        assert_eq!(&back.rgba[0..4], &px(10));
        assert_eq!(&back.rgba[4..8], &px(20));
    }

    #[test]
    fn orientation_2_mirrors_horizontally_keeping_dims() {
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 1,
            rgba: [px(10), px(20)].concat(),
            pixel_format: PixelFormat::Srgb8,
        });
        let out = apply_exif_orientation(img, 2);
        assert_eq!((out.width, out.height), (2, 1));
        assert_eq!(&out.rgba[0..4], &px(20)); // columns swapped
        assert_eq!(&out.rgba[4..8], &px(10));
    }

    #[test]
    fn orientation_moves_linear_f16_pixels_whole() {
        let a: Vec<u8> = (1..=8).collect();
        let b: Vec<u8> = (9..=16).collect();
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 1,
            rgba: [a.clone(), b.clone()].concat(),
            pixel_format: PixelFormat::LinearF16,
        });
        let out = apply_exif_orientation(img, 6);
        assert_eq!((out.width, out.height), (1, 2));
        assert_eq!(out.pixel_format, PixelFormat::LinearF16);
        assert_eq!(out.rgba, [a, b].concat(), "A over B, 8 bytes each");
    }

    #[test]
    fn orientation_leaves_a_short_buffer_unchanged() {
        let img = DecodedImage::new_tracked(DecodedImageFields {
            width: 2,
            height: 2,
            rgba: [px(10), px(20)].concat(),
            pixel_format: PixelFormat::Srgb8,
        });
        let out = apply_exif_orientation(img, 6);
        assert_eq!((out.width, out.height), (2, 2));
        assert_eq!(out.rgba, [px(10), px(20)].concat());
    }
}
