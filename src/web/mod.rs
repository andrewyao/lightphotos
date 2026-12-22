// SPDX-License-Identifier: MIT OR Apache-2.0
//! The browser shell: the canvas, File System Access folders and exports,
//! worker-side decode, the thumbnail cache, page analytics, and the WebMCP
//! agent tools, the sample photos, and the page shown when the app can't start.

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod analytics;
#[cfg(all(target_arch = "wasm32", feature = "heap-stats"))]
pub(crate) mod heap_stats;
pub(crate) mod samples;
#[cfg(target_arch = "wasm32")]
pub(crate) mod unsupported;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_canvas;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_catalog_idb;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_decode;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_export_fs;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_exports;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_folder_store_fs;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_fs;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod web_mcp;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_thumb_cache;
