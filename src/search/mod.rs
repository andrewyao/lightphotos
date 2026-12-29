// SPDX-License-Identifier: MIT OR Apache-2.0
//! Search a catalog's photos two ways. By word (`keyword`): the photo's file
//! name, and on macOS the labels the system gives it. By meaning (`vector`):
//! a SigLIP2 image vector for each photo, matched against the query's. The
//! index lives in the catalog, one SQLite file covering every folder in it.
//!
//! Native only. The word search needs no download. The models are downloaded on first use, with the user's
//! consent, into the app's data directory; none ship in the app.

pub mod keyword;
#[cfg(target_os = "macos")]
pub mod labels;
pub mod models;
pub mod store;
pub mod vector;
