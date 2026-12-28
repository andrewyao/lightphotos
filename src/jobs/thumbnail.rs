// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reduced-size decodes and the on-disk thumbnail cache. macOS asks ImageIO
//! for a thumbnail. Other targets try the file's embedded preview, then fall
//! back to a full decode and resize. The cache stores one JPEG per photo in
//! `<dir>/.lightphotos/`, beside the folder store sidecars. The wasm32 build reads
//! and writes the same files through `web/web_thumb_cache.rs`.

#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::ffi::{OsStr, OsString};
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(target_os = "macos")]
use objc2_core_foundation::{
    kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionary,
    CFNumber, CFNumberType, CFRetained, CFString,
};
#[cfg(target_os = "macos")]
use objc2_image_io::{
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailFromImageIfAbsent,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceThumbnailMaxPixelSize,
};

#[cfg(target_os = "macos")]
use crate::decode::image_decode::cgimage_to_rgba;
#[cfg(not(target_os = "macos"))]
use crate::decode::image_decode::DecodedImageFields;
use crate::decode::image_decode::{DecodedImage, PixelFormat};

/// Whether ImageIO may substitute the file's embedded preview for a real
/// decode-at-size.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedPreview {
    /// Use the embedded preview when there is one. Fast, and detailed enough
    /// for small grid thumbnails.
    UseIfPresent,
    /// Always decode the full image. For the Loupe's screen-fit preview,
    /// where a ~1600px embedded preview looks soft.
    Never,
}

/// Where a decode's pixels came from. The Loupe's title shows it as a dot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// The camera's JPEG stored inside the file.
    Embedded,
    /// Decoded from the image data itself.
    Decoded,
}

/// Decode `path` with its longest side at most `max_px`. ImageIO scales
/// during decode, which is much cheaper than `image_decode::decode`'s full
/// decode followed by a downscale.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn decode_at_size(
    path: &Path,
    max_px: u32,
    embedded: EmbeddedPreview,
) -> Result<DecodedImage, String> {
    let source = crate::decode::image_decode::open_image_source(path)?;

    let options = build_thumbnail_options(max_px, embedded)?;

    // SAFETY: `options` holds documented thumbnail keys with CFBoolean and
    // CFNumber values of the right types.
    let image: CFRetained<_> = unsafe { source.thumbnail_at_index(0, Some(&options)) }
        .ok_or("ImageIO could not create thumbnail")?;

    let w = objc2_core_graphics::CGImage::width(Some(&image)) as u32;
    let h = objc2_core_graphics::CGImage::height(Some(&image)) as u32;
    if w == 0 || h == 0 {
        return Err("thumbnail has zero dimension".into());
    }

    cgimage_to_rgba(&image, w, h)
}

/// Decode `path` with its longest side at most `max_px`. Without ImageIO
/// there is no scaled decode, so this is a full decode plus resize, unless
/// `UseIfPresent` finds an embedded preview first.
#[cfg(not(target_os = "macos"))]
#[hotpath::measure]
pub fn decode_at_size(
    path: &Path,
    max_px: u32,
    embedded: EmbeddedPreview,
) -> Result<DecodedImage, String> {
    match embedded {
        EmbeddedPreview::Never => crate::decode::image_decode::decode(path, max_px),
        EmbeddedPreview::UseIfPresent => try_extract_embedded_preview(path, max_px)
            .map(Ok)
            .unwrap_or_else(|| crate::decode::image_decode::decode(path, max_px)),
    }
}

/// A fast decode of `path` at `max_px`, for the Loupe's first tier and the
/// thumbnail cache. An embedded preview under [`preview_is_large_enough`] is
/// skipped for `source`, a decode of the image data at a size. A JPEG's
/// embedded preview is its EXIF
/// thumbnail, often 160x120: Sony's is 4:3 and letterboxed, so it showed the
/// photo at the wrong aspect ratio until the sharper tier landed.
///
/// ImageIO does not report whether it used the embedded preview, so a short
/// result is retried with `source`. ImageIO decodes a JPEG at a reduced size,
/// so the retry is cheap. For the same reason the origin is inferred: a kept
/// result from a RAW file is its embedded JPEG, since a RAW without one would
/// have been demosaiced, which ImageIO does only when there is no preview.
#[cfg(target_os = "macos")]
#[hotpath::measure]
pub fn decode_speed(
    path: &Path,
    max_px: u32,
    source: impl FnOnce(&Path, u32) -> Result<DecodedImage, String>,
) -> Result<(DecodedImage, Origin), String> {
    let img = decode_at_size(path, max_px, EmbeddedPreview::UseIfPresent)?;
    if preview_is_large_enough(img.width, img.height, max_px) {
        let origin = if crate::decode::image_decode::is_raw_extension(path) {
            Origin::Embedded
        } else {
            Origin::Decoded
        };
        return Ok((img, origin));
    }
    Ok((source(path, max_px)?, Origin::Decoded))
}

/// Off macOS, the same order as `web_decode::decode`: the EXIF thumbnail if it
/// is large enough, then rawler's embedded full image (RAF/CR3), then a
/// `source` decode. Small originals come back at their native size.
///
/// A non-RAW is decoded from the bytes already read rather than through
/// `source`, which would read the file again to do the same decode.
#[cfg(not(target_os = "macos"))]
#[hotpath::measure]
pub fn decode_speed(
    path: &Path,
    max_px: u32,
    source: impl FnOnce(&Path, u32) -> Result<DecodedImage, String>,
) -> Result<(DecodedImage, Origin), String> {
    if let Ok(bytes) = crate::decode::image_decode::read_photo(path) {
        let preview = embedded_preview_from_bytes(&bytes, max_px)
            .filter(|img| preview_is_large_enough(img.width, img.height, max_px))
            .or_else(|| crate::decode::rawler::rawler_full_image_from_bytes(&bytes, max_px));
        if let Some(img) = preview {
            return Ok((img, Origin::Embedded));
        }
        if !crate::decode::image_decode::is_raw_extension(path) {
            let img = crate::decode::image_decode::decode_nonraw_from_bytes(&bytes, max_px)?;
            return Ok((img, Origin::Decoded));
        }
    }
    Ok((source(path, max_px)?, Origin::Decoded))
}

/// The file's embedded preview, fit within `max_px` and never upscaled.
/// `None` on any failure, so the caller falls back to a full decode.
///
/// Reads the EXIF IFD1 thumbnail, which is often only 160x120. Larger
/// maker-specific previews are not parsed, except CR3 and RAF through rawler.
/// There is no minimum size here. [`decode_speed`] applies one.
#[cfg(not(target_os = "macos"))]
#[hotpath::measure]
fn try_extract_embedded_preview(path: &Path, max_px: u32) -> Option<DecodedImage> {
    let bytes = crate::decode::image_decode::read_photo(path).ok()?;
    embedded_preview_from_bytes(&bytes, max_px)
        .or_else(|| crate::decode::rawler::rawler_full_image_from_bytes(&bytes, max_px))
}

/// The EXIF IFD1 thumbnail from file bytes. wasm32 calls this directly
/// because it has no file path.
#[cfg(not(target_os = "macos"))]
#[hotpath::measure]
pub(crate) fn embedded_preview_from_bytes(bytes: &[u8], max_px: u32) -> Option<DecodedImage> {
    let mut reader = std::io::Cursor::new(bytes);
    let source = exif::Reader::new().read_from_container(&mut reader).ok()?;

    let offset = source
        .get_field(exif::Tag::JPEGInterchangeFormat, exif::In::THUMBNAIL)?
        .value
        .get_uint(0)? as usize;
    let length = source
        .get_field(exif::Tag::JPEGInterchangeFormatLength, exif::In::THUMBNAIL)?
        .value
        .get_uint(0)? as usize;
    if length == 0 {
        return None;
    }

    let buf = source.buf();
    let end = offset.checked_add(length)?;
    if end > buf.len() {
        return None;
    }
    let jpeg_bytes = &buf[offset..end];

    // Orientation belongs to the main image, so read it from the primary IFD.
    let orientation = source
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .and_then(|code| u8::try_from(code).ok())
        .and_then(image::metadata::Orientation::from_exif)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let format = Some(image::ImageFormat::Jpeg);
    let img =
        crate::decode::image_decode::decode_fit(jpeg_bytes, format, max_px, Some(orientation))
            .ok()?;
    Some(DecodedImage::new_tracked(DecodedImageFields {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
        pixel_format: PixelFormat::Srgb8,
    }))
}

/// Options for `CGImageSourceCreateThumbnailAtIndex`. `WithTransform` makes
/// ImageIO apply EXIF orientation.
#[cfg(target_os = "macos")]
#[hotpath::measure]
fn build_thumbnail_options(
    max_px: u32,
    embedded: EmbeddedPreview,
) -> Result<CFRetained<CFDictionary>, String> {
    // kCGImageSourceThumbnailMaxPixelSize wants an integer CFNumber.
    let max_px_i: i32 = max_px as i32;
    // SAFETY: value_ptr points at a valid i32 matching SInt32Type.
    let max_px_num = unsafe {
        CFNumber::new(
            None,
            CFNumberType::SInt32Type,
            &max_px_i as *const i32 as *const c_void,
        )
    }
    .ok_or("could not create CFNumber for max pixel size")?;

    // SAFETY: kCFBooleanTrue is a valid static; present at runtime on macOS.
    let bool_true = unsafe { kCFBooleanTrue }.ok_or("kCFBooleanTrue unavailable")?;

    // SAFETY: these statics are valid CFString option keys at runtime.
    let mut keys: [*const c_void; 3] = unsafe {
        [
            match embedded {
                EmbeddedPreview::UseIfPresent => {
                    kCGImageSourceCreateThumbnailFromImageIfAbsent as *const CFString
                }
                EmbeddedPreview::Never => {
                    kCGImageSourceCreateThumbnailFromImageAlways as *const CFString
                }
            } as *const c_void,
            kCGImageSourceThumbnailMaxPixelSize as *const CFString as *const c_void,
            kCGImageSourceCreateThumbnailWithTransform as *const CFString as *const c_void,
        ]
    };
    let mut values: [*const c_void; 3] = [
        bool_true as *const _ as *const c_void,
        &*max_px_num as *const CFNumber as *const c_void,
        bool_true as *const _ as *const c_void,
    ];

    // SAFETY: keys and values hold 3 valid CFType pointers each. The CFType
    // callbacks retain entries, so `max_px_num` may drop afterwards.
    let dict = unsafe {
        CFDictionary::new(
            None,
            keys.as_mut_ptr(),
            values.as_mut_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }
    .ok_or("could not create thumbnail options dictionary")?;

    Ok(dict)
}

/// Longest side of every cached thumbnail. One fixed size, so the cache
/// holds one entry per photo. 512 covers the largest grid cell on a HiDPI
/// display.
pub const THUMB_PX: u32 = 512;

/// Whether a preview reaches at least half of `max_px` on its longest side.
pub(crate) fn preview_is_large_enough(width: u32, height: u32, max_px: u32) -> bool {
    width > 0 && height > 0 && width.max(height) >= max_px.div_ceil(2)
}

/// Suffix of every cache entry name. Not `.xmp`, so the folder store's sidecar
/// scans skip these files.
const CACHE_SUFFIX: &str = ".thumb.jpg";

/// Bump to invalidate every existing entry on native and web. Every build
/// computes the same key, so a folder shared between them (a synced drive,
/// or the browser build) keeps one set. v4 marks the block-shrink resize
/// (`image_decode::fit`); macOS's ImageIO thumbnails regenerate once too.
const CACHE_KEY_VERSION: &[u8] = b"lightphotos-thumb-v4";

/// Cache key from the source's mtime and length. FNV-1a instead of
/// `DefaultHasher`, so keys are stable across runs. The path is not hashed,
/// so moving a folder keeps its cache valid.
///
/// The mtime is in milliseconds because the browser's `File.lastModified` is.
/// Native and web builds must compute the same key to share entries.
pub(crate) fn cache_key(mtime_ms: u64, len: u64) -> u64 {
    let mut h = crate::hash::Fnv1a::new();
    h.write(CACHE_KEY_VERSION);
    h.write(&mtime_ms.to_le_bytes());
    h.write(&len.to_le_bytes());
    h.finish()
}

/// Cache entry name `<photo filename>.<key:016x>.thumb.jpg`. Built with
/// `OsString::push` so non-UTF-8 names round-trip exactly.
pub(crate) fn cache_name(photo: &OsStr, key: u64) -> OsString {
    let mut name = photo.to_os_string();
    name.push(format!(".{key:016x}{CACHE_SUFFIX}"));
    name
}

/// Split a cache entry name into photo name and key. `None` for anything
/// else, so the sweep leaves sidecars and user files alone. Needs UTF-8, so
/// the sweep never removes entries for non-UTF-8 photo names.
pub(crate) fn parse_cache_name(name: &OsStr) -> Option<(OsString, u64)> {
    let rest = name.to_str()?.strip_suffix(CACHE_SUFFIX)?;
    // The key is the last field. The photo name may contain dots.
    let (photo, hex) = rest.rsplit_once('.')?;
    if photo.is_empty() || hex.len() != 16 {
        return None;
    }
    let key = u64::from_str_radix(hex, 16).ok()?;
    Some((OsString::from(photo), key))
}

/// Current cache entry path for `photo`, or `None` if it cannot be stat'd.
#[cfg(not(target_arch = "wasm32"))]
#[hotpath::measure]
fn entry_path(photo: &Path) -> Option<PathBuf> {
    let dir = photo.parent()?;
    let name = photo.file_name()?;
    Some(
        dir.join(crate::sidecar::SIDECAR_DIR)
            .join(cache_name(name, current_key(photo)?)),
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[hotpath::measure]
fn current_key(photo: &Path) -> Option<u64> {
    let meta = fs::metadata(photo).ok()?;
    let mtime_ms = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let len = crate::apple_photos::cache_len(photo, meta.len());
    Some(cache_key(mtime_ms, len))
}

/// On-disk thumbnail cache in `<photo dir>/.lightphotos/`. It lives beside
/// the photos because the browser can write only inside the picked folder.
/// Writes are best-effort, so a read-only folder decodes every session.
///
/// Nothing is written into a folder the app opened read-only
/// (`docs/design/folder-lock.md` §6): its thumbnails decode each time.
#[cfg(not(target_arch = "wasm32"))]
pub struct ThumbCache {
    read_only: std::sync::Mutex<std::collections::HashSet<crate::sidecar::FolderKey>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ThumbCache {
    /// Also deletes the old central cache in the background.
    pub fn new() -> ThumbCache {
        remove_legacy_cache();
        ThumbCache {
            read_only: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// The folders the app opened read-only, which a thumbnail job still
    /// running after the user moved on must not write into either.
    pub fn set_read_only(&self, folders: std::collections::HashSet<crate::sidecar::FolderKey>) {
        *self
            .read_only
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = folders;
    }

    /// Whether a new entry for `photo` may be written.
    fn may_write(&self, photo: &Path) -> bool {
        let read_only = self
            .read_only
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if read_only.is_empty() {
            return true;
        }
        crate::sidecar::FolderKey::of_photo(photo).is_none_or(|k| !read_only.contains(&k))
    }

    /// The cached thumbnail if current, else decode, cache, and return it.
    #[hotpath::measure]
    pub fn get_or_make(&self, path: &Path) -> Result<Arc<DecodedImage>, String> {
        let entry = entry_path(path);

        // A corrupt entry fails to decode and is overwritten below.
        if let Some(file) = &entry {
            if let Ok(img) = decode_at_size(file, THUMB_PX, EmbeddedPreview::UseIfPresent) {
                return Ok(Arc::new(img));
            }
        }

        // Entries last as long as the photo, so a tiny embedded preview must
        // not become one.
        // ImageIO's decode, not the Loupe's: a cache entry is 8-bit sRGB.
        #[cfg(all(target_os = "macos", feature = "apple-photos"))]
        let stub = crate::apple_photos::is_stub(path)
            .then(|| crate::apple_photos::thumbnail(path, THUMB_PX));
        #[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
        let stub: Option<Result<DecodedImage, String>> = None;
        let img = match stub {
            Some(img) => img?,
            None => {
                decode_speed(path, THUMB_PX, |p, px| {
                    decode_at_size(p, px, EmbeddedPreview::Never)
                })?
                .0
            }
        };
        // A RAW developed off macOS is half float. The Grid uploads
        // thumbnails as sRGB8 and the entry is a JPEG, so both get the sRGB
        // the Loupe would show.
        let img = if img.pixel_format == PixelFormat::Srgb8 {
            img
        } else {
            DecodedImage::new_tracked(crate::decode::image_decode::DecodedImageFields {
                width: img.width,
                height: img.height,
                rgba: crate::develop::image_ops::to_srgb8(&img).into_owned(),
                pixel_format: PixelFormat::Srgb8,
            })
        };
        if let Some(file) = entry.as_ref().filter(|_| self.may_write(path)) {
            let _ = write_entry(file, &img);
        }
        Ok(Arc::new(img))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for ThumbCache {
    fn default() -> Self {
        Self::new()
    }
}

/// wasm32 stub so `loader.rs` compiles unchanged. In the browser the Web
/// Worker pool decodes, and `web/web_thumb_cache.rs` does the caching.
#[cfg(target_arch = "wasm32")]
pub struct ThumbCache;

#[cfg(target_arch = "wasm32")]
impl ThumbCache {
    pub fn new() -> ThumbCache {
        ThumbCache
    }

    #[hotpath::measure]
    pub fn get_or_make(&self, path: &Path) -> Result<std::sync::Arc<DecodedImage>, String> {
        Err(format!(
            "no std::fs on wasm32; {} is decoded by the Worker pool",
            path.display()
        ))
    }
}

#[cfg(target_arch = "wasm32")]
impl Default for ThumbCache {
    fn default() -> Self {
        Self::new()
    }
}

/// JPEG cannot preserve transparency or linear floating-point pixels.
#[hotpath::measure]
pub(crate) fn jpeg_cacheable(img: &DecodedImage) -> bool {
    img.pixel_format == PixelFormat::Srgb8
        && img.rgba.as_chunks::<4>().0.iter().all(|[.., a]| *a == 255)
}

/// Write `img` to `file` as a JPEG via a `.tmp` sibling and rename. Refuses
/// anything [`jpeg_cacheable`] rejects, so those photos decode every session.
#[cfg(not(target_arch = "wasm32"))]
#[hotpath::measure]
fn write_entry(file: &Path, img: &DecodedImage) -> Result<(), String> {
    if !jpeg_cacheable(img) {
        return Err("only opaque sRGB8 images are cacheable as JPEG".into());
    }
    let dir = file.parent().ok_or("cache entry has no parent")?;
    crate::paths::refuse_linked_sidecar_dir(dir).map_err(|e| e.to_string())?;
    crate::paths::create_sidecar_dir(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;

    #[cfg(not(target_os = "macos"))]
    {
        let jpeg = crate::decode::image_encode::encode_jpeg_to_vec(
            img.width,
            img.height,
            &img.rgba,
            crate::decode::image_encode::JpegQuality::Thumbnail,
        )?;
        crate::paths::write_atomic(file, &jpeg, None).map_err(|e| format!("write: {e}"))
    }
    // ImageIO writes the file itself and replaces a symlink rather than
    // following it. Use the same `.<pid>-<n>.tmp` name `write_atomic` does, so
    // two workers that decode the same photo at once (the loader's documented
    // viewport-and-background duplicate) never share a temp file and leave a
    // truncated JPEG under the entry name; `atomic_tmp_target` lets
    // `sweep_orphans` still parse it.
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut tmp = file.as_os_str().to_os_string();
        tmp.push(format!(".{}-{n}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);

        crate::decode::image_encode::encode_jpeg(
            &tmp,
            img.width,
            img.height,
            &img.rgba,
            crate::decode::image_encode::JpegQuality::Thumbnail,
        )?;
        if let Err(e) = fs::rename(&tmp, file) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("rename: {e}"));
        }
        Ok(())
    }
}

/// Age after which a `.tmp` entry is abandoned. A live write takes seconds.
#[cfg(not(target_arch = "wasm32"))]
const TMP_REAP_AFTER: std::time::Duration = std::time::Duration::from_secs(3600);

/// Delete cache entries whose photo is gone or changed, and abandoned `.tmp`
/// files. Runs when a folder opens. This is the only eviction; there is no
/// size budget, since there is one entry per photo.
#[cfg(not(target_arch = "wasm32"))]
#[hotpath::measure]
pub(crate) fn sweep_orphans(dir: &Path) {
    let cache_dir = dir.join(crate::sidecar::SIDECAR_DIR);
    if crate::paths::refuse_linked_sidecar_dir(&cache_dir).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(".tmp") {
            // The age check avoids deleting a temp file a worker is writing.
            let stem = crate::paths::atomic_tmp_target(stem);
            if parse_cache_name(OsStr::new(stem)).is_some() && is_older_than(&entry, TMP_REAP_AFTER)
            {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        let Some((photo, key)) = parse_cache_name(OsStr::new(name)) else {
            continue;
        };
        if current_key(&dir.join(photo)) != Some(key) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// `false` when the mtime is unreadable or in the future, so unknown files
/// are kept.
#[cfg(not(target_arch = "wasm32"))]
fn is_older_than(entry: &fs::DirEntry, age: std::time::Duration) -> bool {
    entry
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| std::time::SystemTime::now().duration_since(m).ok())
        .is_some_and(|elapsed| elapsed > age)
}

/// Delete the old central caches under `~/Library/Caches` on a background
/// thread. They can hold thousands of files, and startup must not wait.
#[cfg(not(target_arch = "wasm32"))]
fn remove_legacy_cache() {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let base = PathBuf::from(home).join("Library/Caches");
    // `Builder::spawn` returns an error instead of panicking.
    let _ = std::thread::Builder::new()
        .name("thumb-cache-reclaim".into())
        .spawn(move || {
            for legacy in ["com.lightphotos/thumbnails", "com.imageviewer/thumbnails"] {
                let _ = fs::remove_dir_all(base.join(legacy));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_invalidates_legacy_opaque_thumbnails() {
        let mut legacy = crate::hash::Fnv1a::new();
        legacy.write(&1_000u64.to_le_bytes());
        legacy.write(&4_096u64.to_le_bytes());
        assert_ne!(cache_key(1_000, 4_096), legacy.finish());
    }

    /// Thumbnails resized straight from full size by Lanczos3 are not
    /// reused, on any build, since every build shares one key.
    #[test]
    fn cache_key_invalidates_full_size_lanczos_thumbnails() {
        let mut v3 = crate::hash::Fnv1a::new();
        v3.write(b"lightphotos-thumb-v3");
        v3.write(&1_000u64.to_le_bytes());
        v3.write(&4_096u64.to_le_bytes());
        assert_ne!(cache_key(1_000, 4_096), v3.finish());
    }

    #[test]
    fn cache_key_invalidates_undersized_previews() {
        let mut legacy = crate::hash::Fnv1a::new();
        legacy.write(b"lightphotos-thumb-v2");
        legacy.write(&1_000u64.to_le_bytes());
        legacy.write(&4_096u64.to_le_bytes());
        assert_ne!(cache_key(1_000, 4_096), legacy.finish());
    }

    #[test]
    fn preview_resolution_policy() {
        assert!(!preview_is_large_enough(160, 120, THUMB_PX));
        assert!(!preview_is_large_enough(255, 192, THUMB_PX));
        assert!(preview_is_large_enough(256, 192, THUMB_PX));
        assert!(preview_is_large_enough(192, 256, THUMB_PX));
        assert!(!preview_is_large_enough(256, 192, 513));
        assert!(!preview_is_large_enough(512, 0, THUMB_PX));
    }

    /// A gray JPEG of `w`x`h` whose EXIF IFD1 holds a 160x120 thumbnail, as a
    /// camera writes it. The thumbnail's 4:3 differs from the photo's 3:2.
    #[cfg(not(target_arch = "wasm32"))]
    fn jpeg_with_exif_thumbnail(dir: &Path, w: u32, h: u32) -> Vec<u8> {
        let encode = |name: &str, w: u32, h: u32| {
            let file = dir.join(name);
            let pixels = vec![128u8; (w * h * 4) as usize];
            crate::decode::image_encode::encode_jpeg(
                &file,
                w,
                h,
                &pixels,
                crate::decode::image_encode::JpegQuality::Export,
            )
            .unwrap();
            fs::read(file).unwrap()
        };
        let main = encode("main.jpg", w, h);
        let thumb = encode("thumb.jpg", 160, 120);

        // Big-endian TIFF: an empty IFD0, then IFD1 with Compression = JPEG
        // and the thumbnail's offset and length. IFD1 is 2 + 3 * 12 + 4 bytes.
        let entry = |tag: u16, kind: u16, value: u32| {
            let mut e = Vec::new();
            e.extend(tag.to_be_bytes());
            e.extend(kind.to_be_bytes());
            e.extend(1u32.to_be_bytes());
            e.extend(value.to_be_bytes());
            e
        };
        let thumb_at = 14 + 2 + 3 * 12 + 4;
        let mut tiff = b"MM\0\x2a".to_vec();
        tiff.extend(8u32.to_be_bytes());
        tiff.extend(0u16.to_be_bytes());
        tiff.extend(14u32.to_be_bytes());
        tiff.extend(3u16.to_be_bytes());
        tiff.extend(entry(0x0103, 3, 6 << 16));
        tiff.extend(entry(0x0201, 4, thumb_at));
        tiff.extend(entry(0x0202, 4, thumb.len() as u32));
        tiff.extend(0u32.to_be_bytes());
        tiff.extend(&thumb);

        let mut app1 = vec![0xFF, 0xE1];
        app1.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
        app1.extend(b"Exif\0\0");
        app1.extend(tiff);
        [&main[..2], &app1, &main[2..]].concat()
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn the_loupe_speed_pass_skips_a_jpegs_tiny_exif_thumbnail() {
        let dir = std::env::temp_dir().join(format!("lp-speed-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, jpeg_with_exif_thumbnail(&dir, 1200, 800)).unwrap();

        let thumb = decode_at_size(&photo, 1024, EmbeddedPreview::UseIfPresent).unwrap();
        assert!(
            thumb.width < 512,
            "fixture must carry a small EXIF thumbnail"
        );

        let (img, origin) = decode_speed(&photo, 1024, |p, px| {
            decode_at_size(p, px, EmbeddedPreview::Never)
        })
        .unwrap();
        assert_eq!(origin, Origin::Decoded, "the EXIF thumbnail is too small");
        // 3:2 from the photo, not the thumbnail's 4:3 (768). 682.67 rounds
        // up on macOS and down elsewhere.
        assert_eq!(img.width, 1024);
        assert!((682..=683).contains(&img.height), "height {}", img.height);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cache_name_round_trips_through_parse() {
        let photo = OsStr::new("IMG_0001.ARW");
        let name = cache_name(photo, 0xa3f1_c07b_91e4_d2f8);
        assert_eq!(
            name.to_str().unwrap(),
            "IMG_0001.ARW.a3f1c07b91e4d2f8.thumb.jpg"
        );

        let (back, key) = parse_cache_name(&name).expect("should parse");
        assert_eq!(back, photo);
        assert_eq!(key, 0xa3f1_c07b_91e4_d2f8);
    }

    // The macOS cache write uses a `.<pid>-<n>.tmp` name so two workers that
    // decode the same photo at once never share a temp file. `sweep_orphans`
    // must still recognise it as a temp of a real entry, or stale temps would
    // accumulate forever. This mirrors sweep_orphans' own parse.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_unique_cache_temp_name_is_reaped_as_its_entry() {
        let entry = cache_name(OsStr::new("my.photo.jpg"), 0xa3f1_c07b_91e4_d2f8);
        let tmp = format!("{}.{}-7.tmp", entry.to_str().unwrap(), std::process::id());
        let stem = tmp.strip_suffix(".tmp").expect("a .tmp name");
        let target = crate::paths::atomic_tmp_target(stem);
        assert_eq!(
            parse_cache_name(OsStr::new(target)),
            Some((OsString::from("my.photo.jpg"), 0xa3f1_c07b_91e4_d2f8)),
            "sweep_orphans must parse the unique temp back to its photo and key"
        );
    }

    #[test]
    fn parse_rejects_non_cache_names() {
        assert!(parse_cache_name(OsStr::new("IMG_0001.ARW.xmp")).is_none());
        assert!(parse_cache_name(OsStr::new("IMG_0001.ARW.thumb.jpg")).is_none());
        assert!(parse_cache_name(OsStr::new("IMG_0001.ARW.abc.thumb.jpg")).is_none());
        assert!(parse_cache_name(OsStr::new("IMG_0001.ARW.zzzzzzzzzzzzzzzz.thumb.jpg")).is_none());
        assert!(parse_cache_name(OsStr::new(".a3f1c07b91e4d2f8.thumb.jpg")).is_none());
    }

    #[test]
    fn key_changes_with_mtime_or_length() {
        let base = cache_key(1_000, 4_096);
        assert_eq!(base, cache_key(1_000, 4_096), "same inputs, same key");
        assert_ne!(base, cache_key(1_001, 4_096), "a touched file must miss");
        assert_eq!(
            base,
            cache_key(
                std::time::Duration::from_nanos(1_000_999_999).as_millis() as u64,
                4_096
            ),
            "sub-millisecond mtime precision must not reach the key"
        );
        assert_ne!(base, cache_key(1_000, 4_097), "a resized file must miss");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn transparency_survives_reopening_and_opaque_images_hit_cache() {
        let dir = std::env::temp_dir().join(format!("lp-alpha-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        const TRANSPARENT: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 168, 8,
            208, 96, 0, 0, 3, 37, 0, 241, 104, 150, 229, 28, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
            96, 130,
        ];
        const OPAQUE: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 168, 8,
            208, 248, 15, 0, 4, 36, 1, 240, 183, 238, 60, 203, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
            96, 130,
        ];
        let cache = ThumbCache::default();
        for (name, png, opaque) in [
            ("transparent.png", TRANSPARENT, false),
            ("opaque.png", OPAQUE, true),
        ] {
            let photo = dir.join(name);
            fs::write(&photo, png).unwrap();
            let entry = entry_path(&photo).unwrap();
            let first = cache.get_or_make(&photo).unwrap();
            assert_eq!(jpeg_cacheable(&first), opaque);
            assert_eq!(entry.exists(), opaque);
            // Opaque images hit the cache. Transparent ones re-decode and
            // keep alpha.
            let second = cache.get_or_make(&photo).unwrap();
            assert_eq!(jpeg_cacheable(&second), opaque);
            assert_eq!(first.rgba[3], second.rgba[3]);
            assert_eq!(entry.exists(), opaque);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// Design row 25: no thumbnail entry is written into a folder the app
    /// opened read-only; another folder's still are.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_read_only_folder_gets_no_thumbnail_entry() {
        const OPAQUE: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 168, 8,
            208, 248, 15, 0, 4, 36, 1, 240, 183, 238, 60, 203, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
            96, 130,
        ];
        let base = std::env::temp_dir().join(format!("lp-thumb-ro-{}", std::process::id()));
        let (ro, rw) = (base.join("ro"), base.join("rw"));
        fs::create_dir_all(&ro).unwrap();
        fs::create_dir_all(&rw).unwrap();
        let cache = ThumbCache::default();
        cache.set_read_only(crate::sidecar::FolderKey::of(&ro).into_iter().collect());
        let mut written = Vec::new();
        for dir in [&ro, &rw] {
            let photo = dir.join("a.png");
            fs::write(&photo, OPAQUE).unwrap();
            cache.get_or_make(&photo).unwrap();
            written.push(entry_path(&photo).unwrap().exists());
        }
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(written, [false, true]);
    }

    /// A `.lightphotos` that links elsewhere is not swept: its "orphans" are
    /// whatever files the link points at.
    #[test]
    #[cfg(unix)]
    fn sweep_leaves_a_linked_sidecar_dir_alone() {
        let dir = std::env::temp_dir().join(format!("lp-sweep-linked-{}", std::process::id()));
        let elsewhere = dir.join("elsewhere");
        let photos = dir.join("photos");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(&photos).unwrap();
        let orphan = elsewhere.join(cache_name(OsStr::new("GONE.JPG"), 7));
        fs::write(&orphan, b"x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, photos.join(crate::sidecar::SIDECAR_DIR)).unwrap();

        sweep_orphans(&photos);
        assert!(orphan.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Covers current, stale, and orphaned entries, a fresh and an abandoned
    /// `.tmp`, a sidecar, and unrelated files.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn sweep_keeps_current_entries_and_sidecars() {
        let dir = std::env::temp_dir().join(format!("lp-sweep-test-{}", std::process::id()));
        let cache = dir.join(crate::sidecar::SIDECAR_DIR);
        fs::create_dir_all(&cache).unwrap();

        let photo = dir.join("IMG_0001.ARW");
        fs::write(&photo, b"pretend raw bytes").unwrap();
        let key = current_key(&photo).unwrap();

        let current = cache.join(cache_name(OsStr::new("IMG_0001.ARW"), key));
        let stale = cache.join(cache_name(OsStr::new("IMG_0001.ARW"), key ^ 1));
        let orphan = cache.join(cache_name(OsStr::new("GONE.JPG"), key));
        let interrupted = cache.join("IMG_0001.ARW.0123456789abcdef.thumb.jpg.tmp");
        let abandoned = cache.join("IMG_0002.ARW.fedcba9876543210.thumb.jpg.tmp");
        let abandoned_atomic = cache.join("IMG_0003.ARW.fedcba9876543210.thumb.jpg.77-3.tmp");
        let sidecar = cache.join("IMG_0001.ARW.xmp");
        for f in [
            &current,
            &stale,
            &orphan,
            &interrupted,
            &abandoned,
            &abandoned_atomic,
            &sidecar,
        ] {
            fs::write(f, b"x").unwrap();
        }
        for old in [&abandoned, &abandoned_atomic] {
            fs::File::options()
                .write(true)
                .open(old)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - TMP_REAP_AFTER * 2)
                .unwrap();
        }

        let malformed = [
            "reference.thumb.jpg",
            "reference.thumb.jpg.tmp",
            "IMG_0001.ARW.abc.thumb.jpg",
            "IMG_0001.ARW.zzzzzzzzzzzzzzzz.thumb.jpg.tmp",
            ".0123456789abcdef.thumb.jpg",
        ];
        for name in malformed {
            fs::write(cache.join(name), b"unrelated user file").unwrap();
        }

        sweep_orphans(&dir);
        for name in malformed {
            assert!(cache.join(name).exists(), "{name} must survive");
        }

        assert!(current.exists(), "an entry matching its photo must survive");
        assert!(sidecar.exists(), "sidecars are not ours to delete");
        assert!(!stale.exists(), "an entry from before an edit must go");
        assert!(!orphan.exists(), "an entry whose photo is gone must go");
        assert!(
            interrupted.exists(),
            "a temp file a live writer may still hold must survive"
        );
        assert!(
            !abandoned.exists(),
            "a temp file older than any live write must go"
        );
        assert!(
            !abandoned_atomic.exists(),
            "an abandoned write_atomic temp file must go"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
