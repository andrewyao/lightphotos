// SPDX-License-Identifier: MIT OR Apache-2.0
//! Search a catalog's photos by what is in them. Each photo indexed gets a
//! SigLIP2 image vector, and a query is matched against those vectors by
//! meaning. The index lives in the catalog, one SQLite file covering every
//! folder in it.
//!
//! Native only. The models are downloaded on first use, with the user's
//! consent, into the app's data directory; none ship in the app.

pub mod models;
pub mod store;
pub mod vector;
