// SPDX-License-Identifier: MIT OR Apache-2.0

//! The sample photos behind the home page's "Try with sample photos". They
//! are copied into the Origin Private File System, whose folders need no
//! permission prompt, and open like a picked folder. The visitor can't browse
//! that storage, so exports of them go to the browser's downloads instead.

use std::path::Path;

/// The samples' folder, and the start of its kept name: `keepFolder` numbers
/// it when a picked folder already has the name.
const DIR: &str = "LightPhotos Samples";

/// The files in `assets/samples/`, which the build serves beside the wasm.
#[cfg(any(target_arch = "wasm32", test))]
const FILES: [&str; 8] = [
    "autumn-1.jpg",
    "autumn-2.jpg",
    "coast.jpg",
    "dunes.jpg",
    "lake-town.jpg",
    "lake.jpg",
    "pine.jpg",
    "river.jpg",
];

/// Whether `path` is the samples' folder or in it.
pub(crate) fn holds(path: &Path) -> bool {
    path.components()
        .next()
        .and_then(|root| root.as_os_str().to_str())
        .is_some_and(|root| root.starts_with(DIR))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{download, open};

#[cfg(target_arch = "wasm32")]
mod browser {
    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{FileSystemDirectoryHandle, FileSystemGetDirectoryOptions};

    use super::{DIR, FILES};
    use crate::web::web_folder_store_fs::write_file;
    use crate::web::web_fs::{self, is_not_found, js_error_string, PickedFolder};

    /// Fetch whichever samples aren't stored yet and open their folder.
    /// Ratings and edits from an earlier visit are still there.
    pub(crate) async fn open() -> Result<PickedFolder, String> {
        let window = web_sys::window().ok_or("no window")?;
        let storage: FileSystemDirectoryHandle =
            JsFuture::from(window.navigator().storage().get_directory())
                .await
                .map_err(|e| js_error_string(&e))?
                .unchecked_into();
        let opts = FileSystemGetDirectoryOptions::new();
        opts.set_create(true);
        let dir: FileSystemDirectoryHandle =
            JsFuture::from(storage.get_directory_handle_with_options(DIR, &opts))
                .await
                .map_err(|e| js_error_string(&e))?
                .unchecked_into();

        let base = web_fs::asset_dir();
        let mut fetches = Vec::new();
        for name in FILES {
            if !stored(&dir, name).await? {
                // A fetch runs from the moment it is made, so these load together.
                let fetch = window.fetch_with_str(&format!("{base}/samples/{name}"));
                fetches.push((name, JsFuture::from(fetch)));
            }
        }
        for (name, fetch) in fetches {
            let bytes = body(fetch).await.map_err(|e| format!("{name}: {e}"))?;
            write_file(&dir, name, &bytes).await?;
        }
        web_fs::keep_and_list(dir).await
    }

    /// Whether `name` is there with its bytes. An interrupted write leaves an
    /// empty file.
    async fn stored(dir: &FileSystemDirectoryHandle, name: &str) -> Result<bool, String> {
        match JsFuture::from(dir.get_file_handle(name)).await {
            Ok(handle) => Ok(web_fs::stat(&handle.unchecked_into()).await?.size() > 0.0),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(js_error_string(&e)),
        }
    }

    async fn body(fetch: JsFuture) -> Result<Vec<u8>, String> {
        let response: web_sys::Response = fetch
            .await
            .map_err(|e| js_error_string(&e))?
            .dyn_into()
            .map_err(|_| "not a Response")?;
        if !response.ok() {
            return Err(format!("HTTP {}", response.status()));
        }
        let buffer = response.array_buffer().map_err(|e| js_error_string(&e))?;
        let buffer = JsFuture::from(buffer)
            .await
            .map_err(|e| js_error_string(&e))?;
        Ok(js_sys::Uint8Array::new(&buffer).to_vec())
    }

    // The URL outlives the click because the browser reads it after `click`
    // returns.
    #[wasm_bindgen(inline_js = r#"
export function saveDownload(name, bytes) {
  const url = URL.createObjectURL(new Blob([bytes]));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}
"#)]
    extern "C" {
        #[wasm_bindgen(js_name = saveDownload, catch)]
        fn save_download(
            name: &str,
            bytes: js_sys::Uint8Array,
        ) -> Result<(), wasm_bindgen::JsValue>;
    }

    /// Save `bytes` as `name` in the browser's downloads.
    pub(crate) fn download(name: &str, bytes: &[u8]) -> Result<(), String> {
        // `from` copies out of the shared wasm memory, which a Blob refuses.
        save_download(name, js_sys::Uint8Array::from(bytes)).map_err(|e| js_error_string(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_the_samples_folder_under_any_kept_name_and_nothing_else() {
        assert!(holds(Path::new("LightPhotos Samples")));
        assert!(holds(Path::new("LightPhotos Samples/Exports/lake.jpg")));
        assert!(holds(Path::new("LightPhotos Samples (2)/lake.jpg")));
        assert!(!holds(Path::new("Photos/LightPhotos Samples/lake.jpg")));
        assert!(!holds(Path::new("Photos")));
        assert!(!holds(Path::new("")));
    }

    /// A name with no file would fail the whole button with a 404.
    #[test]
    fn every_sample_is_in_the_assets_the_build_serves() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/samples");
        for name in FILES {
            assert!(dir.join(name).is_file(), "{name}");
        }
    }
}
