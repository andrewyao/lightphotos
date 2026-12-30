// SPDX-License-Identifier: MIT OR Apache-2.0
//! SigLIP2 vectors: an image's from its pixels, a query's from its words,
//! in one space where a photo and a phrase describing it lie close. Each
//! vector is unit length, so the dot product of two is their cosine.
//!
//! The image and text towers load separately: indexing needs only the image
//! tower, a search only the text tower.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::search::store::PhotoVector;
use candle_core::{DType, Device, Tensor};
use candle_nn::{Module, VarBuilder};
use candle_transformers::models::siglip;

#[derive(Debug)]
pub enum VectorError {
    Load(String),
    Model(String),
    /// The pixels don't match the stated size, or there are none.
    BadImage,
    /// The model returned a vector of the wrong length, or one that isn't
    /// finite.
    BadOutput,
    EmptyQuery,
}

impl std::fmt::Display for VectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VectorError::Load(e) => write!(f, "could not load the search model: {e}"),
            VectorError::Model(e) => write!(f, "the search model failed: {e}"),
            VectorError::BadImage => write!(f, "the image is empty or malformed"),
            VectorError::BadOutput => write!(f, "the search model gave a malformed result"),
            VectorError::EmptyQuery => write!(f, "the search is empty"),
        }
    }
}

fn model_err(e: candle_core::Error) -> VectorError {
    VectorError::Model(e.to_string())
}

/// Opaque sRGB8 pixels, 4 bytes each, tightly packed. The fourth byte is
/// ignored.
pub struct Rgba8<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

/// The model's config is a few hundred bytes; anything far larger is not it.
const MAX_CONFIG_BYTES: usize = 64 << 10;
const MAX_TOKENIZER_BYTES: usize = 64 << 20;
const MAX_HEADER_BYTES: u64 = 16 << 20;
const MAX_TENSOR_BYTES: u64 = 2 << 30;

/// The GPU through Metal on macOS, else the CPU.
fn device() -> Device {
    #[cfg(target_os = "macos")]
    if let Ok(metal) = Device::new_metal(0) {
        return metal;
    }
    Device::Cpu
}

fn read(dir: &Path, name: &str, max: usize) -> Result<Vec<u8>, VectorError> {
    match crate::paths::read_capped(&dir.join(name), max) {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(VectorError::Load(format!("{name} is larger than expected"))),
        Err(e) => Err(VectorError::Load(format!("{name}: {e}"))),
    }
}

/// Loads the config and the weights of one tower, `prefix`.
fn load(
    dir: &Path,
    prefix: &str,
) -> Result<(siglip::Config, VarBuilder<'static>, Device), VectorError> {
    let config: siglip::Config =
        serde_json::from_slice(&read(dir, "config.json", MAX_CONFIG_BYTES)?)
            .map_err(|e| VectorError::Load(format!("config.json: {e}")))?;
    let device = device();
    let name = "model.safetensors";
    let mut file = std::fs::File::open(dir.join(name))
        .map_err(|e| VectorError::Load(format!("{name}: {e}")))?;
    let tensors = read_tensors(&mut file, &format!("{prefix}."), &device)
        .map_err(|e| VectorError::Load(format!("{name}: {e}")))?;
    let vb = VarBuilder::from_tensors(tensors, DType::F32, &device).pp(prefix);
    Ok((config, vb, device))
}

/// One tensor in a safetensors header.
#[derive(serde::Deserialize)]
struct TensorEntry {
    dtype: String,
    shape: Vec<usize>,
    /// Start and end, counted from the end of the header.
    data_offsets: (u64, u64),
}

/// The tensors of the safetensors `file` whose names start with `prefix`,
/// read one at a time. The other tower's weights never reach memory, and no
/// copy of the file stays behind. Mapping the file would do that too, but it
/// is `unsafe` in candle, and a file changed under the mapping would be
/// undefined behavior.
fn read_tensors(
    file: &mut (impl Read + Seek),
    prefix: &str,
    device: &Device,
) -> Result<HashMap<String, Tensor>, String> {
    let mut len = [0u8; 8];
    file.read_exact(&mut len).map_err(|e| e.to_string())?;
    let len = u64::from_le_bytes(len);
    if len > MAX_HEADER_BYTES {
        return Err("its header is larger than expected".into());
    }
    let mut header = vec![0u8; len as usize];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;
    let header: HashMap<String, serde_json::Value> =
        serde_json::from_slice(&header).map_err(|e| e.to_string())?;
    let data_start = len + 8;

    let mut out = HashMap::new();
    for (name, entry) in header {
        if !name.starts_with(prefix) {
            continue;
        }
        let entry: TensorEntry =
            serde_json::from_value(entry).map_err(|e| format!("{name}: {e}"))?;
        if entry.dtype != "F32" {
            return Err(format!("{name} is {}, not F32", entry.dtype));
        }
        let (start, end) = entry.data_offsets;
        let bytes = entry
            .shape
            .iter()
            .try_fold(4u64, |n, &d| n.checked_mul(d as u64))
            .filter(|&n| n <= MAX_TENSOR_BYTES && end.checked_sub(start) == Some(n))
            .ok_or_else(|| format!("{name} has a size that doesn't match its shape"))?;
        let at = data_start
            .checked_add(start)
            .ok_or_else(|| format!("{name} is outside the file"))?;
        file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        // Grows as bytes arrive, so a header that promises more than the
        // file holds can't allocate it.
        let mut data = Vec::new();
        file.by_ref()
            .take(bytes)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() as u64 != bytes {
            return Err(format!("{name} runs past the end of the file"));
        }
        let tensor = Tensor::from_raw_buffer(&data, DType::F32, &entry.shape, device)
            .map_err(|e| format!("{name}: {e}"))?;
        out.insert(name, tensor);
    }
    Ok(out)
}

/// A model vector as a unit-length `Vec`, or `BadOutput` for the wrong
/// length, a non-finite value or a zero vector.
fn unit(t: &Tensor, dim: usize) -> Result<Vec<f32>, VectorError> {
    let v: Vec<f32> = t
        .to_dtype(DType::F32)
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1())
        .map_err(model_err)?;
    normalized(v, dim).ok_or(VectorError::BadOutput)
}

fn normalized(mut v: Vec<f32>, dim: usize) -> Option<Vec<f32>> {
    if v.len() != dim || !v.iter().all(|x| x.is_finite()) {
        return None;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_normal() {
        return None;
    }
    v.iter_mut().for_each(|x| *x /= norm);
    Some(v)
}

pub struct ImageEncoder {
    model: siglip::VisionModel,
    size: usize,
    dim: usize,
    device: Device,
}

impl ImageEncoder {
    /// Loads the image tower from a directory holding the model's files.
    pub fn load(dir: &Path) -> Result<Self, VectorError> {
        let (config, vb, device) = load(dir, "vision_model")?;
        let cfg = &config.vision_config;
        let model = siglip::VisionModel::new(cfg, true, vb)
            .map_err(|e| VectorError::Load(e.to_string()))?;
        Ok(Self {
            model,
            size: cfg.image_size,
            dim: cfg.hidden_size,
            device,
        })
    }

    /// The image's unit vector. A wide image gets one for each of its
    /// squares, end to end.
    pub fn embed(&self, img: &Rgba8) -> Result<Vec<f32>, VectorError> {
        let mut vecs = Vec::new();
        for view in views(img.width, img.height) {
            let chw = fill_square(img, view, self.size).ok_or(VectorError::BadImage)?;
            let input = Tensor::from_vec(chw, (1, 3, self.size, self.size), &self.device)
                .map_err(model_err)?;
            let out = self.model.forward(&input).map_err(model_err)?;
            vecs.extend(unit(&out, self.dim)?);
        }
        Ok(vecs)
    }
}

pub struct QueryEncoder {
    model: siglip::TextModel,
    tokenizer: tokenizers::Tokenizer,
    max_len: usize,
    pad: u32,
    dim: usize,
    device: Device,
}

impl QueryEncoder {
    /// Loads the text tower and its tokenizer.
    pub fn load(dir: &Path) -> Result<Self, VectorError> {
        let (config, vb, device) = load(dir, "text_model")?;
        let cfg = &config.text_config;
        let model =
            siglip::TextModel::new(cfg, vb).map_err(|e| VectorError::Load(e.to_string()))?;
        let tokenizer =
            tokenizers::Tokenizer::from_bytes(read(dir, "tokenizer.json", MAX_TOKENIZER_BYTES)?)
                .map_err(|e| VectorError::Load(format!("tokenizer.json: {e}")))?;
        Ok(Self {
            model,
            tokenizer,
            max_len: cfg.max_position_embeddings,
            pad: cfg.pad_token_id,
            dim: cfg.hidden_size,
            device,
        })
    }

    /// The query's unit vector. A query longer than the model reads is cut
    /// to what it reads.
    pub fn embed(&self, query: &str) -> Result<Vec<f32>, VectorError> {
        // The model learned from lowercase text, and its tokenizer doesn't do
        // this itself: "Flower Closeup" would match fewer photos.
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Err(VectorError::EmptyQuery);
        }
        let encoding = self
            .tokenizer
            .encode(query.as_str(), true)
            .map_err(|e| VectorError::Model(e.to_string()))?;
        let ids = padded(encoding.get_ids(), self.max_len, self.pad);
        let input = Tensor::new(ids.as_slice(), &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(model_err)?;
        let out = self.model.forward(&input).map_err(model_err)?;
        unit(&out, self.dim)
    }
}

/// How far below the best match, as a cosine, a photo still counts as one.
/// Five of the model's logits. On the 11 labelled queries of the search
/// prototype it kept 0.89 of the right photos at 0.85 precision; the best
/// fixed count, ten, kept 0.88 at 0.72.
const MATCH_MARGIN: f32 = 0.044;

/// Below this cosine nothing is a match, so a search for something no photo
/// shows brings up few photos or none, not the least wrong ones. Measured on
/// 2,000 labelled COCO val2017 photos in folders of 300, with the margin above:
///
/// | floor | precision | recall | valid searches left empty | photos shown for an absent thing |
/// |-------|-----------|--------|---------------------------|----------------------------------|
/// | 0.07  | 0.74      | 0.71   | 1%                        | 5.2                              |
/// | 0.08  | 0.80      | 0.67   | 4%                        | 2.5                              |
/// | 0.09  | 0.87      | 0.61   | 10%                       | 0.6                              |
///
/// The searches were COCO's 80 object names, and a photo was right when the
/// object fills 1% of it. Of 500 searches by a photo's caption, 98% found the photo at 0.08.
///
/// A search of the catalog looks through more photos. In all 5,000 of val2017,
/// with "absent" counted by searching only the photos without the object:
///
/// | photos | floor | precision | recall | left empty | median shown for an absent thing |
/// |--------|-------|-----------|--------|------------|----------------------------------|
/// | 300    | 0.08  | 0.79      | 0.66   | 4%         | 1                                |
/// | 2,000  | 0.08  | 0.82      | 0.61   | 0%         | 7                                |
/// | 5,000  | 0.08  | 0.85      | 0.57   | 0%         | 17                               |
/// | 5,000  | 0.09  | 0.87      | 0.55   | 0%         | 6                                |
///
/// Real matches stay as precise, so one floor serves both.
const MATCH_FLOOR: f32 = 0.08;

/// The highest cosine of `query` with a photo's vectors. Every vector is unit
/// length, so the dot product is the cosine. `None` when they are of another
/// length.
fn best(photo: &[f32], query: &[f32]) -> Option<f32> {
    if query.is_empty() || !photo.len().is_multiple_of(query.len()) {
        return None;
    }
    photo
        .chunks_exact(query.len())
        .map(|v| query.iter().zip(v).map(|(a, b)| a * b).sum())
        .reduce(f32::max)
}

/// The photos that match `query`, best first.
pub fn matches(query: &[f32], photos: &[PhotoVector]) -> Vec<PathBuf> {
    let mut scored: Vec<(f32, &PathBuf)> = photos
        .iter()
        .filter_map(|(p, v)| Some((best(v, query)?, p)))
        .filter(|(score, _): &(f32, _)| *score >= MATCH_FLOOR)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let cut = scored
        .first()
        .map_or(f32::INFINITY, |(best, _)| best - MATCH_MARGIN);
    scored
        .into_iter()
        .take_while(|(score, _)| *score >= cut)
        .map(|(_, p)| p.clone())
        .collect()
}

/// `ids` cut or padded to exactly `len`, as the text tower takes them.
fn padded(ids: &[u32], len: usize, pad: u32) -> Vec<u32> {
    let mut out: Vec<u32> = ids.iter().copied().take(len).collect();
    out.resize(len, pad);
    out
}

/// How the model is shown a photo, for the index's config: a change here
/// makes every stored vector stale.
pub const VIEWS: &str = "squeezed to 256 px, squares over 2:1";
/// A photo with one side more than this many times the other is wide: it is
/// split, since squeezing it into one square would distort it too much. 16:9
/// is not wide.
const WIDE: f64 = 2.0;
/// The most squares a wide photo is split into. A longer one gets the same
/// number, each squeezed.
const MAX_SQUARES: usize = 8;

/// The part of a photo the model sees at once, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// How many squares a photo is split into, or `None` when it isn't wide.
fn squares(width: u32, height: u32) -> Option<usize> {
    let (long, short) = (width.max(height), width.min(height));
    let ratio = f64::from(long) / f64::from(short.max(1));
    // One more than fit side by side, so they overlap and what one cuts in
    // two is whole in the next.
    (ratio > WIDE).then(|| (ratio as usize).saturating_add(1).min(MAX_SQUARES))
}

/// The long side to decode a wide photo at, so that each of its squares has
/// the pixels the model takes. `None` when it isn't wide.
pub fn wide_decode_px(width: u32, height: u32) -> Option<u32> {
    squares(width, height).map(|n| n as u32 * 256)
}

/// The whole photo, or a wide one's squares from end to end.
fn views(width: u32, height: u32) -> Vec<View> {
    let (w, h) = (f64::from(width), f64::from(height));
    let whole = View {
        x: 0.0,
        y: 0.0,
        w,
        h,
    };
    let Some(n) = squares(width, height) else {
        return vec![whole];
    };
    let long = w.max(h);
    let side = w.min(h).max(long / n as f64);
    let step = (long - side) / (n - 1) as f64;
    (0..n)
        .map(|i| {
            let at = i as f64 * step;
            if w > h {
                View {
                    x: at,
                    w: side,
                    ..whole
                }
            } else {
                View {
                    y: at,
                    h: side,
                    ..whole
                }
            }
        })
        .collect()
}

/// `view` squeezed into a `size` square, as planar RGB in `[-1, 1]`: the
/// model's input, as SigLIP2's own preprocessing makes it. Each output pixel
/// averages the source pixels under it, so a large image doesn't alias.
/// `None` when the image is empty or its pixels don't fit its size.
fn fill_square(img: &Rgba8, view: View, size: usize) -> Option<Vec<f32>> {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 || size == 0 || img.pixels.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    // The source pixels under output pixel `i` of a side that starts at
    // `start` and is `len` long.
    let span = |i: usize, start: f64, len: f64, limit: usize| -> (usize, usize) {
        let scale = len / size as f64;
        let from = start + i as f64 * scale;
        let lo = (from.floor().max(0.0) as usize).min(limit - 1);
        let hi = ((from + scale).ceil() as usize).clamp(lo + 1, limit);
        (lo, hi)
    };
    let plane = size * size;
    let mut out = vec![0f32; 3 * plane];
    for oy in 0..size {
        let (sy, ey) = span(oy, view.y, view.h, h);
        for ox in 0..size {
            let (sx, ex) = span(ox, view.x, view.w, w);
            let mut sum = [0u32; 3];
            for y in sy..ey {
                for x in sx..ex {
                    let i = (y * w + x) * 4;
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u32::from(img.pixels[i + c]);
                    }
                }
            }
            let n = ((ey - sy) * (ex - sx)) as f32;
            for (c, s) in sum.iter().enumerate() {
                out[c * plane + oy * size + ox] = *s as f32 / n / 127.5 - 1.0;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = f(x, y);
                px.extend([r, g, b, 255]);
            }
        }
        px
    }

    fn squeezed(img: &Rgba8, size: usize) -> Option<Vec<f32>> {
        fill_square(img, views(img.width, img.height)[0], size)
    }

    #[test]
    fn a_rectangular_photo_is_seen_to_its_edges() {
        // 3:2, with only the leftmost and rightmost sixths white.
        let px = rgba(12, 8, |x, _| {
            if (2..10).contains(&x) {
                [0; 3]
            } else {
                [255; 3]
            }
        });
        let img = Rgba8 {
            width: 12,
            height: 8,
            pixels: &px,
        };
        assert_eq!(views(12, 8).len(), 1);
        let row = &squeezed(&img, 6).unwrap()[..6];
        assert_eq!(row, [1.0, -1.0, -1.0, -1.0, -1.0, 1.0]);
    }

    #[test]
    fn only_a_wide_photo_is_split_and_its_squares_cover_it() {
        for (w, h) in [(300, 200), (1920, 1080), (1080, 1920), (400, 200), (1, 1)] {
            assert_eq!(views(w, h).len(), 1, "{w}x{h}");
            assert_eq!(wide_decode_px(w, h), None);
        }
        for (w, h, n) in [(500, 200, 3), (600, 200, 4), (1600, 200, 8), (9000, 200, 8)] {
            let across = views(w, h);
            assert_eq!(across.len(), n, "{w}x{h}");
            assert_eq!(across[0].x, 0.0);
            for pair in across.windows(2) {
                assert!(
                    pair[1].x <= pair[0].x + pair[0].w + 1e-6,
                    "a gap in {w}x{h}"
                );
            }
            let last = across[n - 1];
            assert!((last.x + last.w - f64::from(w)).abs() < 1e-6);
            let down = views(h, w);
            assert_eq!(
                (down.len(), down[n - 1].y, down[n - 1].h),
                (n, last.x, last.w)
            );
        }
        assert_eq!(views(u32::MAX, 1).len(), MAX_SQUARES);
        assert_eq!(views(0, 0).len(), 1);
    }

    #[test]
    fn a_wide_photo_matches_by_its_best_square() {
        let photos = [
            at("plain", 0.12),
            (
                PathBuf::from("wide"),
                vec![0.01, 1.0, 0.15, 0.98, 0.02, 1.0],
            ),
            (PathBuf::from("cut short"), vec![0.15, 0.98, 0.15]),
        ];
        assert_eq!(names(matches(&[1.0, 0.0], &photos)), ["wide", "plain"]);
        assert!(matches(&[], &photos).is_empty());
    }

    #[test]
    fn channels_come_out_planar() {
        let px = rgba(2, 2, |_, _| [255, 0, 0]);
        let img = Rgba8 {
            width: 2,
            height: 2,
            pixels: &px,
        };
        let chw = squeezed(&img, 2).unwrap();
        assert_eq!(chw[..4], [1.0; 4]);
        assert_eq!(chw[4..], [-1.0; 8]);
    }

    #[test]
    fn a_short_or_empty_buffer_is_refused() {
        let px = vec![0u8; 15];
        assert!(squeezed(
            &Rgba8 {
                width: 2,
                height: 2,
                pixels: &px
            },
            4
        )
        .is_none());
        assert!(squeezed(
            &Rgba8 {
                width: 0,
                height: 2,
                pixels: &[]
            },
            4
        )
        .is_none());
        let huge = Rgba8 {
            width: u32::MAX,
            height: u32::MAX,
            pixels: &[],
        };
        assert!(squeezed(&huge, 4).is_none());
    }

    #[test]
    fn a_small_image_is_scaled_up_without_reading_past_its_edge() {
        let px = rgba(3, 1, |x, _| [x as u8 * 100; 3]);
        let chw = squeezed(
            &Rgba8 {
                width: 3,
                height: 1,
                pixels: &px,
            },
            5,
        )
        .unwrap();
        assert_eq!(chw.len(), 3 * 25);
        assert!(chw.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn model_output_must_be_finite_nonzero_and_the_right_length() {
        assert_eq!(normalized(vec![3.0, 4.0], 2), Some(vec![0.6, 0.8]));
        assert_eq!(normalized(vec![3.0, 4.0], 3), None);
        assert_eq!(normalized(vec![f32::NAN, 1.0], 2), None);
        assert_eq!(normalized(vec![0.0, 0.0], 2), None);
    }

    fn weights(header: &str, data: &[u8]) -> std::io::Cursor<Vec<u8>> {
        let mut file = (header.len() as u64).to_le_bytes().to_vec();
        file.extend(header.as_bytes());
        file.extend(data);
        std::io::Cursor::new(file)
    }

    #[test]
    fn only_the_tensors_asked_for_are_read() {
        let mut file = weights(
            r#"{"__metadata__":{"format":"pt"},
                "text.a":{"dtype":"F32","shape":[2],"data_offsets":[4,12]},
                "image.b":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#,
            &[9.0f32, 1.0, 2.0].map(f32::to_le_bytes).concat(),
        );
        let got = read_tensors(&mut file, "text.", &Device::Cpu).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["text.a"].to_vec1::<f32>().unwrap(), [1.0, 2.0]);
    }

    #[test]
    fn malformed_weights_are_an_error_not_a_panic() {
        let tensor = |shape: &str, offsets: &str| {
            format!(r#"{{"t.a":{{"dtype":"F32","shape":{shape},"data_offsets":{offsets}}}}}"#)
        };
        let max = u64::MAX;
        for header in [
            "not json".to_string(),
            tensor("[2]", "[0,4]"),
            tensor("[1]", "[4,0]"),
            tensor("[1]", "[100,104]"),
            tensor("[100]", "[0,400]"),
            tensor("[1]", &format!("[{},{max}]", max - 4)),
            tensor("[18446744073709551615,8]", "[0,4]"),
            r#"{"t.a":{"dtype":"F16","shape":[2],"data_offsets":[0,4]}}"#.to_string(),
        ] {
            let mut file = weights(&header, &[0; 4]);
            assert!(
                read_tensors(&mut file, "t.", &Device::Cpu).is_err(),
                "{header}"
            );
        }
        for bytes in [&[][..], &[1, 2, 3], &[0xff; 8], &[200, 0, 0, 0, 0, 0, 0, 0]] {
            let mut file = std::io::Cursor::new(bytes);
            assert!(read_tensors(&mut file, "t.", &Device::Cpu).is_err());
        }
    }

    fn at(name: &str, cosine: f32) -> PhotoVector {
        (
            PathBuf::from(name),
            vec![cosine, (1.0 - cosine * cosine).sqrt()],
        )
    }

    fn names(found: Vec<PathBuf>) -> Vec<String> {
        found.iter().map(|p| p.display().to_string()).collect()
    }

    #[test]
    fn matches_come_best_first_and_stop_well_below_the_best() {
        let photos = [at("close", 0.13), at("far", 0.09), at("best", 0.15)];
        assert_eq!(names(matches(&[1.0, 0.0], &photos)), ["best", "close"]);
    }

    #[test]
    fn a_query_nothing_shows_matches_nothing() {
        let photos = [at("a", 0.05), at("b", 0.04)];
        assert!(matches(&[1.0, 0.0], &photos).is_empty());
        assert!(matches(&[1.0, 0.0], &[]).is_empty());
    }

    #[test]
    fn a_damaged_vector_never_matches() {
        let photos = [
            (PathBuf::from("nan"), vec![f32::NAN, 0.0]),
            (PathBuf::from("short"), vec![1.0]),
            at("good", 0.15),
        ];
        assert_eq!(names(matches(&[1.0, 0.0], &photos)), ["good"]);
    }

    #[test]
    fn query_tokens_are_cut_or_padded_to_the_model_length() {
        assert_eq!(padded(&[5, 6, 7], 5, 1), vec![5, 6, 7, 1, 1]);
        assert_eq!(padded(&[5, 6, 7], 2, 1), vec![5, 6]);
    }

    /// Needs the SigLIP2 files: `LP_SIGLIP2_DIR=<dir> cargo test -- --ignored`.
    #[test]
    #[ignore = "needs the SigLIP2 model files"]
    fn a_red_square_is_closer_to_red_than_to_a_dog() {
        let dir = std::path::PathBuf::from(std::env::var("LP_SIGLIP2_DIR").unwrap());
        let images = ImageEncoder::load(&dir).unwrap();
        let queries = QueryEncoder::load(&dir).unwrap();
        let px = rgba(64, 64, |_, _| [220, 20, 20]);
        let v = images
            .embed(&Rgba8 {
                width: 64,
                height: 64,
                pixels: &px,
            })
            .unwrap();
        let dot = |q: &str| -> f32 {
            let t = queries.embed(q).unwrap();
            v.iter().zip(&t).map(|(a, b)| a * b).sum()
        };
        assert!(dot("a red square") > dot("a dog playing in the grass"));
        assert_eq!(dot("A Red SQUARE"), dot("a red square"));

        // A red square at the far end of a panorama is found by its square.
        let px = rgba(1280, 256, |x, _| {
            if x < 1024 {
                [30, 60, 160]
            } else {
                [220, 20, 20]
            }
        });
        let wide = images
            .embed(&Rgba8 {
                width: 1280,
                height: 256,
                pixels: &px,
            })
            .unwrap();
        let t = queries.embed("a red square").unwrap();
        assert_eq!(wide.len(), 6 * t.len());
        let near: f32 = wide[..t.len()].iter().zip(&t).map(|(a, b)| a * b).sum();
        assert!(best(&wide, &t).unwrap() > near);
    }
}
