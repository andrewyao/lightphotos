// SPDX-License-Identifier: MIT OR Apache-2.0
//! Model weights on disk: which files a model needs, where they live, and
//! fetching them. Each file is pinned to a repository revision, a size and a
//! SHA-256, so a download that was cut short, tampered with or changed
//! upstream is refused rather than loaded.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct ModelFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub struct ModelSpec {
    /// The directory under the store's root. Changes with the revision, so
    /// a new revision never mixes with the old files.
    pub id: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub files: &'static [ModelFile],
}

/// SigLIP2 base at 256 px (Apache 2.0). It scored 0.87 precision at five on
/// the search prototype's 77 photos, from pixels alone.
pub const SIGLIP2: ModelSpec = ModelSpec {
    id: "siglip2-base-patch16-256-3f9f96cb",
    repo: "google/siglip2-base-patch16-256",
    revision: "3f9f96cb90da5dbc758b01813f2f6f1aee24c1ab",
    files: &[
        ModelFile {
            name: "config.json",
            size: 276,
            sha256: "7b5aedcb8893e31376e129c1ffd7a5392f1a806dbc793ce53eda220c2ec59edf",
        },
        ModelFile {
            name: "tokenizer.json",
            size: 34_363_039,
            sha256: "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322",
        },
        ModelFile {
            name: "model.safetensors",
            size: 1_500_985_224,
            sha256: "6125cacc01fa93bdc98a0c5101cefcd69b2ed1f8ab4f38d86f4ad5984f5dc863",
        },
    ],
};

impl ModelSpec {
    pub fn download_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    fn url(&self, file: &ModelFile) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, file.name
        )
    }
}

#[derive(Debug)]
pub enum ModelError {
    Io(std::io::Error),
    Network(String),
    /// The file arrived, but not as pinned.
    Mismatch {
        file: &'static str,
    },
    Cancelled,
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::Io(e) => write!(f, "could not save the model: {e}"),
            ModelError::Network(e) => write!(f, "could not download the model: {e}"),
            ModelError::Mismatch { file } => {
                write!(f, "the downloaded {file} is not the expected file")
            }
            ModelError::Cancelled => write!(f, "the download was stopped"),
        }
    }
}

impl From<std::io::Error> for ModelError {
    fn from(e: std::io::Error) -> Self {
        ModelError::Io(e)
    }
}

/// The models directory, `<data dir>/models`.
/// Opens a file's download stream. A test hands in bytes instead.
type Open<'a> = &'a dyn Fn(&str) -> Result<Box<dyn Read>, ModelError>;

pub struct ModelStore {
    root: PathBuf,
}

impl ModelStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn dir(&self, spec: &ModelSpec) -> PathBuf {
        self.root.join(spec.id)
    }

    /// Whether every file is present at its pinned size. The hash was checked
    /// when the file was saved, and a file is only ever saved whole.
    pub fn is_ready(&self, spec: &ModelSpec) -> bool {
        let dir = self.dir(spec);
        spec.files
            .iter()
            .all(|f| file_has_size(&dir.join(f.name), f.size))
    }

    /// Fetch each missing file. `progress` gets `(bytes so far, total)`;
    /// setting `cancel` stops at the next chunk.
    pub fn download(
        &self,
        spec: &ModelSpec,
        progress: &dyn Fn(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<(), ModelError> {
        self.fetch(spec, progress, cancel, &|url| {
            let resp = ureq::get(url)
                .call()
                .map_err(|e| ModelError::Network(e.to_string()))?;
            Ok(Box::new(resp.into_body().into_reader()))
        })
    }

    fn fetch(
        &self,
        spec: &ModelSpec,
        progress: &dyn Fn(u64, u64),
        cancel: &AtomicBool,
        open: Open,
    ) -> Result<(), ModelError> {
        let dir = self.dir(spec);
        std::fs::create_dir_all(&dir)?;
        let total = spec.download_bytes();
        let mut done = 0u64;
        for file in spec.files {
            let dest = dir.join(file.name);
            if file_has_size(&dest, file.size) {
                done = done.saturating_add(file.size);
                progress(done, total);
                continue;
            }
            let mut body = open(&spec.url(file))?;
            let mut failure = None;
            let saved = crate::paths::write_atomic_with(
                &dest,
                None,
                true,
                |out| match copy_checked(&mut body, out, file, cancel, &mut |n| {
                    progress(done.saturating_add(n), total)
                }) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        failure = Some(e);
                        Err(std::io::Error::other("download failed"))
                    }
                },
                || Ok(()),
            );
            if let Some(e) = failure {
                return Err(e);
            }
            saved?;
            done = done.saturating_add(file.size);
        }
        Ok(())
    }
}

fn file_has_size(path: &Path, size: u64) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// Copy `body` into `out`, refusing it unless it is exactly `file.size`
/// bytes with `file.sha256`. Reads no more than one byte past the pinned
/// size, so a server that sends too much can't fill the disk.
fn copy_checked(
    body: &mut dyn Read,
    out: &mut std::fs::File,
    file: &ModelFile,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), ModelError> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1 << 20];
    let mut got = 0u64;
    let mismatch = || ModelError::Mismatch { file: file.name };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ModelError::Cancelled);
        }
        let n = body.read(&mut buf)?;
        if n == 0 {
            break;
        }
        got = got.saturating_add(n as u64);
        if got > file.size {
            return Err(mismatch());
        }
        let chunk = buf.get(..n).ok_or_else(mismatch)?;
        hash.update(chunk);
        out.write_all(chunk)?;
        progress(got);
    }
    let digest = hash.finish();
    if got != file.size || hex(digest.as_ref()) != file.sha256 {
        return Err(mismatch());
    }
    out.sync_all()?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: ModelFile = ModelFile {
        name: "hello.txt",
        size: 5,
        // sha256("hello")
        sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
    };
    const SPEC: ModelSpec = ModelSpec {
        id: "test-model",
        repo: "test/model",
        revision: "abc",
        files: &[HELLO],
    };

    fn serve(bytes: &'static [u8]) -> impl Fn(&str) -> Result<Box<dyn Read>, ModelError> {
        move |_| Ok(Box::new(bytes))
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store() -> (Scratch, ModelStore) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!("lp-models-{}-{n}", std::process::id()));
        let store = ModelStore::new(tmp.join("models"));
        (Scratch(tmp), store)
    }

    #[test]
    fn a_file_with_the_pinned_hash_is_saved_and_ready() {
        let (_tmp, store) = store();
        let cancel = AtomicBool::new(false);
        store
            .fetch(&SPEC, &|_, _| {}, &cancel, &serve(b"hello"))
            .unwrap();
        assert!(store.is_ready(&SPEC));
        let saved = std::fs::read(store.dir(&SPEC).join("hello.txt")).unwrap();
        assert_eq!(saved, b"hello");
    }

    #[test]
    fn a_wrong_short_or_long_file_is_refused_and_nothing_is_left() {
        for body in [&b"jello"[..], b"hell", b"hello!"] {
            let (_tmp, store) = store();
            let cancel = AtomicBool::new(false);
            let bytes: &'static [u8] = Box::leak(body.to_vec().into_boxed_slice());
            let got = store.fetch(&SPEC, &|_, _| {}, &cancel, &serve(bytes));
            assert!(
                matches!(got, Err(ModelError::Mismatch { file: "hello.txt" })),
                "{body:?}: {got:?}"
            );
            assert!(!store.is_ready(&SPEC));
            let left: Vec<_> = std::fs::read_dir(store.dir(&SPEC)).unwrap().collect();
            assert!(left.is_empty(), "{body:?} left {left:?}");
        }
    }

    #[test]
    fn a_cancelled_download_saves_nothing() {
        let (_tmp, store) = store();
        let cancel = AtomicBool::new(true);
        let got = store.fetch(&SPEC, &|_, _| {}, &cancel, &serve(b"hello"));
        assert!(matches!(got, Err(ModelError::Cancelled)));
        assert!(!store.is_ready(&SPEC));
    }

    /// Fetches the real SigLIP2 files, 1.5 GB:
    /// `LP_MODEL_DOWNLOAD_DIR=<dir> cargo test -- --ignored`.
    #[test]
    #[ignore = "downloads 1.5 GB"]
    fn the_pinned_siglip2_files_download_and_verify() {
        let dir = PathBuf::from(std::env::var("LP_MODEL_DOWNLOAD_DIR").unwrap());
        let store = ModelStore::new(dir);
        store
            .download(&SIGLIP2, &|_, _| {}, &AtomicBool::new(false))
            .unwrap();
        assert!(store.is_ready(&SIGLIP2));
    }

    #[test]
    fn a_ready_file_is_not_fetched_again() {
        let (_tmp, store) = store();
        let cancel = AtomicBool::new(false);
        store
            .fetch(&SPEC, &|_, _| {}, &cancel, &serve(b"hello"))
            .unwrap();
        let refuse = |_: &str| -> Result<Box<dyn Read>, ModelError> {
            Err(ModelError::Network("should not be called".into()))
        };
        store.fetch(&SPEC, &|_, _| {}, &cancel, &refuse).unwrap();
    }
}
