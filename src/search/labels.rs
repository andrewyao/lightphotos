// SPDX-License-Identifier: MIT OR Apache-2.0
//! What macOS sees in a photo: the words `VNClassifyImageRequest` gives it,
//! from a fixed list of about 1300, such as `dog` or `palm_tree`. The request
//! came with macOS 10.15, below the oldest the app runs on.

use objc2::ClassType;
use objc2_vision::VNClassifyImageRequest;

use super::keyword::Label;
use super::vector::Rgba8;
use crate::scoring::vision::{perform, Source};

pub const MODEL: &str = "VNClassifyImageRequest";

/// Labels less sure than this are not worth their room in the index. Lower
/// than what a search asks for, so that can move without indexing again.
const KEPT: f32 = 0.1;

/// Which of Apple's classifiers this macOS runs. A newer one sees other
/// things, so its labels are kept apart.
pub fn revision() -> usize {
    // SAFETY: argument-free initializer returning an owned request, then a
    // plain property getter on it.
    unsafe { VNClassifyImageRequest::new().revision() }
}

/// `image`'s labels, the surest first.
pub fn classify(image: &Rgba8) -> Result<Vec<Label>, String> {
    let picture = crate::scoring::judge::cgimage(image.pixels, image.width, image.height)?;
    // Worker threads have no autorelease pool of their own, and Vision
    // autoreleases freely; without one each photo would leak until exit.
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: argument-free initializer returning an owned request.
        let request = unsafe { VNClassifyImageRequest::new() };
        perform(Source::Image(&picture), &[request.as_super().as_super()])?;
        // SAFETY: getter on a request `perform` has finished with.
        let found = unsafe { request.results() }.ok_or("macOS gave no labels")?;
        let mut labels: Vec<Label> = found
            .iter()
            // SAFETY: plain property getters on a retained observation.
            .map(|o| unsafe { (o.identifier().to_string(), o.confidence()) })
            .filter(|(_, sure)| *sure >= KEPT)
            .collect();
        labels.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(labels)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blue_sky_over_grass_is_labelled_and_a_bad_buffer_is_an_error() {
        let (w, h) = (256u32, 256u32);
        let pixels: Vec<u8> = (0..h)
            .flat_map(|y| {
                (0..w).flat_map(move |x| {
                    let n = ((x * 7 + y * 13) % 23) as u8;
                    if y < h / 2 {
                        [90, 150, 225 + n, 255]
                    } else {
                        [40 + n, 120 + n * 2, 30 + n, 255]
                    }
                })
            })
            .collect();
        let image = |pixels| Rgba8 {
            width: w,
            height: h,
            pixels,
        };
        let labels = classify(&image(&pixels)).unwrap();
        assert!(!labels.is_empty());
        assert!(labels.iter().all(|(_, c)| (KEPT..=1.0).contains(c)));
        assert!(classify(&image(&pixels[..100])).is_err());
    }

    #[test]
    fn a_tiny_or_very_thin_photo_is_no_error() {
        for (width, height) in [(1, 1), (512, 1), (1, 512), (2, 2)] {
            let pixels = vec![128; (width * height * 4) as usize];
            let image = Rgba8 {
                width,
                height,
                pixels: &pixels,
            };
            assert!(classify(&image).is_ok(), "{width}x{height}");
        }
    }
}
