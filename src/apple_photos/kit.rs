// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every PhotoKit call, each wrapped in a safe function that blocks until
//! Photos answers or a timeout passes. Call them off the UI thread.

use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, SystemTime};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
use objc2::{sel, AnyThread};
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSBundle, NSData, NSDate, NSDictionary, NSError, NSString, NSURL};
use objc2_photos::{
    PHAccessLevel, PHAdjustmentData, PHAsset, PHAssetChangeRequest, PHAssetMediaType,
    PHAssetResource, PHAssetResourceManager, PHAssetResourceRequestOptions, PHAssetResourceType,
    PHAuthorizationStatus, PHContentEditingInput, PHContentEditingInputRequestOptions,
    PHContentEditingOutput, PHImageContentMode, PHImageManager, PHImageRequestOptions,
    PHPhotoLibrary,
};

use crate::decode::image_decode::{cgimage_to_rgba, is_raw_extension, DecodedImage};

/// A download that makes no progress for this long has failed.
const STALLED: Duration = Duration::from_secs(60);
/// `PHPhotosErrorUserCancelled`.
const USER_CANCELLED: isize = 3072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Granted,
    /// The user said no, now or before, or has not been asked.
    Denied,
    /// Screen Time or a device profile forbids it.
    Restricted,
    /// Not run from the app bundle. macOS kills a program that asks for
    /// photos without the bundle's usage text, so it is never asked.
    NoBundle,
}

fn has_usage_text() -> bool {
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str("NSPhotoLibraryUsageDescription"))
        .is_some()
}

fn access_of(status: PHAuthorizationStatus) -> Access {
    match status {
        PHAuthorizationStatus::Authorized | PHAuthorizationStatus::Limited => Access::Granted,
        PHAuthorizationStatus::Restricted => Access::Restricted,
        _ => Access::Denied,
    }
}

/// The access the app has now. Never asks.
pub(crate) fn access() -> Access {
    if !has_usage_text() {
        return Access::NoBundle;
    }
    // SAFETY: a class method that takes a plain value.
    access_of(unsafe {
        PHPhotoLibrary::authorizationStatusForAccessLevel(PHAccessLevel::ReadWrite)
    })
}

/// [`access`], asking the user first if they were never asked. Blocks until
/// they answer.
pub(crate) fn ask_access() -> Access {
    if !has_usage_text() {
        return Access::NoBundle;
    }
    let (tx, rx) = channel();
    let answered = RcBlock::new(move |status: PHAuthorizationStatus| {
        let _ = tx.send(access_of(status));
    });
    // SAFETY: the bundle has the usage text this needs. Photos copies the
    // block, which owns all it uses and may run on any thread.
    unsafe {
        PHPhotoLibrary::requestAuthorizationForAccessLevel_handler(
            PHAccessLevel::ReadWrite,
            &answered,
        );
    }
    rx.recv().unwrap_or(Access::Denied)
}

fn granted() -> Result<(), String> {
    match access() {
        Access::Granted => Ok(()),
        _ => Err("LightPhotos has no access to Apple Photos".into()),
    }
}

fn text(e: &NSError) -> String {
    e.localizedDescription().to_string()
}

fn system_time(date: &NSDate) -> Option<SystemTime> {
    let secs = date.timeIntervalSince1970();
    let span = Duration::try_from_secs_f64(secs.abs()).ok()?;
    if secs < 0.0 {
        SystemTime::UNIX_EPOCH.checked_sub(span)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(span)
    }
}

/// Every photo's identifier and capture date.
pub(crate) fn list() -> Result<Vec<(String, Option<SystemTime>)>, String> {
    granted()?;
    // SAFETY: access is granted, and no options are passed.
    let all = unsafe { PHAsset::fetchAssetsWithMediaType_options(PHAssetMediaType::Image, None) };
    // SAFETY: plain property reads on a live result, which never changes
    // once fetched, so every index below its count is valid.
    Ok(unsafe {
        (0..all.count())
            .map(|i| {
                let asset = all.objectAtIndex(i);
                let taken = asset.creationDate().and_then(|d| system_time(&d));
                (asset.localIdentifier().to_string(), taken)
            })
            .collect()
    })
}

fn assets(ids: &[String]) -> Result<Vec<Retained<PHAsset>>, String> {
    granted()?;
    let ids: Vec<_> = ids.iter().map(|id| NSString::from_str(id)).collect();
    let ids = NSArray::from_retained_slice(&ids);
    // SAFETY: access is granted, `ids` holds strings, and an identifier
    // Photos doesn't know is left out of the result.
    let found = unsafe { PHAsset::fetchAssetsWithLocalIdentifiers_options(&ids, None) };
    // SAFETY: every index is below the fixed result's count.
    Ok(unsafe { (0..found.count()).map(|i| found.objectAtIndex(i)).collect() })
}

fn asset(id: &str) -> Result<Retained<PHAsset>, String> {
    assets(&[id.to_string()])?
        .pop()
        .ok_or_else(|| "this photo is no longer in Apple Photos".to_string())
}

/// The file that is `asset`'s original: the RAW of a RAW and JPEG pair, else
/// the photo as it was taken or imported.
fn original(asset: &PHAsset) -> Option<(Retained<PHAssetResource>, String)> {
    // SAFETY: `asset` is live, and these only read it and its resources.
    let files: Vec<_> = unsafe {
        PHAssetResource::assetResourcesForAsset(asset)
            .iter()
            .filter(|r| {
                [
                    PHAssetResourceType::Photo,
                    PHAssetResourceType::AlternatePhoto,
                ]
                .contains(&r.r#type())
            })
            .map(|r| {
                let name = r.originalFilename().to_string();
                (r, name)
            })
            .collect()
    };
    let raw = files
        .iter()
        .position(|(_, n)| is_raw_extension(Path::new(n)));
    let photo = || {
        files.iter().position(|(r, _)| {
            // SAFETY: a plain property read.
            let kind = unsafe { r.r#type() };
            kind == PHAssetResourceType::Photo
        })
    };
    raw.or_else(photo).and_then(|i| files.into_iter().nth(i))
}

/// The original file's name of each of the photos `ids`, with its
/// identifier. Takes milliseconds a photo.
pub(crate) fn file_names(ids: &[String]) -> Result<Vec<(String, String)>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(assets(ids)?
        .iter()
        .filter_map(|a| {
            let (_, name) = original(a)?;
            // SAFETY: a plain property read.
            Some((unsafe { a.localIdentifier() }.to_string(), name))
        })
        .collect())
}

/// The photo as Photos shows it, about `max_px` on its long side. Photos
/// keeps these on the Mac, so the network is only the second try.
pub(crate) fn thumbnail(id: &str, max_px: u32) -> Result<DecodedImage, String> {
    let asset = asset(id)?;
    request_image(&asset, max_px, false).or_else(|_| request_image(&asset, max_px, true))
}

fn request_image(asset: &PHAsset, max_px: u32, network: bool) -> Result<DecodedImage, String> {
    let (tx, rx) = channel();
    let landed = RcBlock::new(move |image: *mut NSImage, _: *mut NSDictionary| {
        // SAFETY: Photos passes null or an image that lives for this call.
        let image = unsafe { image.as_ref() }.ok_or("Apple Photos has no thumbnail");
        let _ = tx.send(image.map_err(String::from).and_then(pixels));
    });
    let side = f64::from(max_px);
    // SAFETY: `asset` is live. A synchronous request runs the block, which
    // owns all it uses, before this returns.
    unsafe {
        let options = PHImageRequestOptions::new();
        options.setSynchronous(true);
        options.setNetworkAccessAllowed(network);
        PHImageManager::defaultManager()
            .requestImageForAsset_targetSize_contentMode_options_resultHandler(
                asset,
                CGSize::new(side, side),
                PHImageContentMode::AspectFit,
                Some(&options),
                &landed,
            );
    }
    rx.try_recv()
        .map_err(|_| "Apple Photos sent no thumbnail".to_string())?
}

fn pixels(image: &NSImage) -> Result<DecodedImage, String> {
    // SAFETY: a null rectangle and no context or hints ask for the image at
    // its own size.
    let image =
        unsafe { image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }
            .ok_or("Apple Photos sent an unreadable thumbnail")?;
    let side = |n: usize| u32::try_from(n).ok().filter(|n| *n > 0);
    let w = side(objc2_core_graphics::CGImage::width(Some(&image)));
    let h = side(objc2_core_graphics::CGImage::height(Some(&image)));
    let (w, h) = w.zip(h).ok_or("Apple Photos sent an empty thumbnail")?;
    cgimage_to_rgba(&image, w, h)
}

/// Writes the photo's original to `to`, which must not exist, from this Mac
/// or from iCloud.
pub(crate) fn download(id: &str, to: &Path) -> Result<(), String> {
    enum News {
        Progress,
        Done(Result<(), String>),
    }
    let asset = asset(id)?;
    let (file, _) = original(&asset).ok_or("Apple Photos has no original for this photo")?;
    let to = to.to_str().ok_or("the settings folder's path isn't text")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(to));
    let (tx, rx) = channel();
    let moving = tx.clone();
    let progress = RcBlock::new(move |_: f64| {
        let _ = moving.send(News::Progress);
    });
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: Photos passes null or an error that lives for this call.
        let error = unsafe { error.as_ref() };
        let _ = tx.send(News::Done(error.map_or(Ok(()), |e| Err(text(e)))));
    });
    // SAFETY: `file` and `url` are live. Photos copies both blocks, which own
    // all they use and may run on any thread; `progress` outlives the setter.
    unsafe {
        let options = PHAssetResourceRequestOptions::new();
        options.setNetworkAccessAllowed(true);
        options.setProgressHandler(RcBlock::as_ptr(&progress));
        PHAssetResourceManager::defaultManager()
            .writeDataForAssetResource_toFile_options_completionHandler(
                &file,
                &url,
                Some(&options),
                &done,
            );
    }
    loop {
        match rx.recv_timeout(STALLED) {
            Ok(News::Progress) => {}
            Ok(News::Done(result)) => return result,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return Err("the download from iCloud stopped responding".into())
            }
        }
    }
}

/// Moves the photos to Recently Deleted, after macOS asks the user.
/// `Ok(false)` when they said no.
pub(crate) fn delete(ids: &[String]) -> Result<bool, String> {
    let found = NSArray::from_retained_slice(&assets(ids)?);
    let change = RcBlock::new(move || {
        // SAFETY: runs inside the library's change block, on live assets.
        unsafe { PHAssetChangeRequest::deleteAssets(ProtocolObject::from_ref(&*found)) };
    });
    // SAFETY: the block is valid for the call, which returns after it ran.
    let result = unsafe {
        PHPhotoLibrary::sharedPhotoLibrary().performChangesAndWait_error(RcBlock::as_ptr(&change))
    };
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.code() == USER_CANCELLED => Ok(false),
        Err(e) => Err(text(&e)),
    }
}

/// One photo's part of [`send`].
pub(crate) struct Edit {
    pub(crate) id: String,
    /// A JPEG to show in place of the original.
    pub(crate) version: Option<PathBuf>,
    pub(crate) favorite: bool,
}

/// Names the edits as this app's, so Photos offers Revert to Original.
const ADJUSTMENT_ID: &str = "app.lightphotos";

/// Whether Photos holds an edited version of each of the photos `ids`,
/// counted.
pub(crate) fn count_edited(ids: &[String]) -> Result<usize, String> {
    let edited = |a: &Retained<PHAsset>| {
        if a.respondsToSelector(sel!(hasAdjustments)) {
            // SAFETY: a plain property read this macOS has.
            return unsafe { a.hasAdjustments() };
        }
        // macOS 11 has no such property, but lists the edits as a file.
        // SAFETY: `a` is live, and these only read it and its resources.
        unsafe {
            PHAssetResource::assetResourcesForAsset(a)
                .iter()
                .any(|r| r.r#type() == PHAssetResourceType::AdjustmentData)
        }
    };
    Ok(assets(ids)?.iter().filter(|a| edited(a)).count())
}

/// Makes every edit in one change, so macOS asks at most once and a failure
/// leaves the library as it was.
pub(crate) fn send(edits: &[Edit]) -> Result<(), String> {
    let mut ready = Vec::with_capacity(edits.len());
    for edit in edits {
        let asset = asset(&edit.id)?;
        let output = match &edit.version {
            Some(jpeg) => Some(edited_version(&asset, jpeg)?),
            None => None,
        };
        ready.push((asset, output, edit.favorite));
    }
    let change = RcBlock::new(move || {
        for (asset, output, favorite) in &ready {
            // SAFETY: runs inside the library's change block, on live
            // objects.
            unsafe {
                let request = PHAssetChangeRequest::changeRequestForAsset(asset);
                if let Some(output) = output {
                    request.setContentEditingOutput(Some(output));
                }
                if *favorite {
                    request.setFavorite(true);
                }
            }
        }
    });
    // SAFETY: the block is valid for the call, which returns after it ran.
    unsafe {
        PHPhotoLibrary::sharedPhotoLibrary().performChangesAndWait_error(RcBlock::as_ptr(&change))
    }
    .map_err(|e| text(&e))
}

/// `jpeg` as an edit of `asset`, ready for a change request.
fn edited_version(
    asset: &PHAsset,
    jpeg: &Path,
) -> Result<Retained<PHContentEditingOutput>, String> {
    enum News {
        Progress,
        Done(Result<Retained<PHContentEditingInput>, String>),
    }
    let (tx, rx) = channel();
    let moving = tx.clone();
    let progress = RcBlock::new(move |_: f64, _: NonNull<Bool>| {
        let _ = moving.send(News::Progress);
    });
    // The versions come from the original, so Photos should hand over that
    // and not a version with its own edits in it.
    let from_original = RcBlock::new(|_: NonNull<PHAdjustmentData>| Bool::YES);
    let done = RcBlock::new(
        move |input: *mut PHContentEditingInput, info: NonNull<NSDictionary>| {
            // SAFETY: Photos passes null or an input that lives for this
            // call; retaining it keeps it after. It is only read from then
            // on, by the one thread that receives it.
            let input = unsafe { Retained::retain(input) };
            let _ = info;
            let _ =
                tx.send(News::Done(input.ok_or_else(|| {
                    "Apple Photos can't edit this photo".to_string()
                })));
        },
    );
    // SAFETY: `asset` is live. Photos copies the blocks, which own all they
    // use and may run on any thread.
    unsafe {
        let options = PHContentEditingInputRequestOptions::new();
        options.setNetworkAccessAllowed(true);
        options.setCanHandleAdjustmentData(&from_original);
        options.setProgressHandler(Some(&progress));
        asset.requestContentEditingInputWithOptions_completionHandler(Some(&options), &done);
    }
    let input = loop {
        match rx.recv_timeout(STALLED) {
            Ok(News::Progress) => {}
            Ok(News::Done(input)) => break input?,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return Err("Apple Photos stopped responding".into())
            }
        }
    };
    // SAFETY: `input` is live, and the strings and data are copied. Photos
    // asks for some data in an edit but never reads it.
    let (output, to) = unsafe {
        let output = PHContentEditingOutput::initWithContentEditingInput(
            PHContentEditingOutput::alloc(),
            &input,
        );
        let data = PHAdjustmentData::initWithFormatIdentifier_formatVersion_data(
            PHAdjustmentData::alloc(),
            &NSString::from_str(ADJUSTMENT_ID),
            &NSString::from_str("1"),
            &NSData::with_bytes(b"LightPhotos"),
        );
        output.setAdjustmentData(Some(&data));
        let to = output.renderedContentURL();
        (output, to)
    };
    let to = to.path().ok_or("Apple Photos gave no place for the edit")?;
    std::fs::copy(jpeg, Path::new(&to.to_string())).map_err(|e| e.to_string())?;
    Ok(output)
}
