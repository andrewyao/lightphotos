// SPDX-License-Identifier: MIT OR Apache-2.0
//! Work off the UI thread: the decode loader and its caches, the on-disk
//! thumbnail cache, and the scoring and search-index pools.

pub(crate) mod cache_limits;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod index;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod library;
pub(crate) mod loader;
pub(crate) mod photo_job;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod query;
pub(crate) mod score;
pub(crate) mod thumbnail;
pub(crate) mod tier;
