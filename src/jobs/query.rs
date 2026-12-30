// SPDX-License-Identifier: MIT OR Apache-2.0

//! A search off the UI thread: one worker looks for a folder's photos, or a
//! whole catalog's, by word, in file names and labels, and with the model
//! here by meaning too.
//! The model loads on the first query that uses it and stays loaded while the
//! pool lives, so the App keeps the pool while a search shows and drops it
//! after.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::jobs::index::{photo_key, Configs};
use crate::jobs::library::{list_photos, Listing};
use crate::search::keyword::{Hit, Words};
use crate::search::store::{ConfigId, SearchStore};
use crate::search::vector::{matches, QueryEncoder};
use crate::sidecar::FolderKey;
use crate::worker_pool::WorkerPool;

/// The photos to search.
pub enum Scope {
    /// These, one folder's.
    Photos(Vec<PathBuf>),
    /// Every one in these folders and below.
    Roots(Vec<PathBuf>),
}

pub struct QueryRequest {
    /// Tells this query's answer from an earlier one's.
    pub id: u64,
    pub text: String,
    pub catalog_dir: PathBuf,
    /// The model, when it is downloaded. Without it the search is by word.
    pub model_dir: Option<PathBuf>,
    pub scope: Scope,
}

#[derive(Default)]
pub struct Matches {
    /// Best first.
    pub photos: Vec<PathBuf>,
    /// The photos the index lacks something for, so the search could not
    /// look at them fully.
    pub unindexed: Vec<PathBuf>,
    /// The folders a [`Scope::Roots`] search found its photos in.
    pub folders: HashSet<FolderKey>,
    /// The folders of a [`Scope::Roots`] search that aren't there.
    pub missing: Vec<PathBuf>,
    /// Months of Apple Photos with no files to search yet.
    pub unopened_months: usize,
}

pub struct QueryPool {
    pool: WorkerPool<QueryRequest, Matches>,
}

/// The model, and the last query with its vector: a search runs again
/// whenever more of the folder is indexed.
#[derive(Default)]
struct Worker {
    encoder: Option<QueryEncoder>,
    last: Option<(String, Vec<f32>)>,
}

impl Worker {
    fn search(&mut self, req: &QueryRequest) -> Result<Matches, String> {
        let store = SearchStore::open(&req.catalog_dir).map_err(|e| e.to_string())?;
        let configs = Configs::open(&store, req.model_dir.is_some()).map_err(|e| e.to_string())?;
        // A folder's photos are each checked against their files. A whole
        // catalog has too many for that on a slow drive, so it is searched as
        // it was indexed, and only what matches is checked.
        let (listing, indexed) = match &req.scope {
            Scope::Photos(photos) => (
                Listing {
                    photos: photos.clone(),
                    ..Listing::default()
                },
                None,
            ),
            Scope::Roots(roots) => (
                list_photos(roots),
                Some(store.keys().map_err(|e| e.to_string())?),
            ),
        };
        let photos = &listing.photos;
        let key = |p: &Path| match &indexed {
            Some(keys) => keys.get(p).copied(),
            None => photo_key(p),
        };
        let roots = match &req.scope {
            Scope::Photos(_) => &[][..],
            Scope::Roots(roots) => roots,
        };
        let words = by_word(&store, &req.text, photos, roots, configs.labels, key)?;
        let mut unindexed = words.unlabelled;
        let mut meant = Vec::new();
        if let (Some(dir), Some(config)) = (&req.model_dir, configs.vector) {
            let query = self.vector(&req.text, dir)?;
            let (vectors, missing) = store
                .vectors(photos, config, query.len(), key)
                .map_err(|e| e.to_string())?;
            meant = matches(&query, &vectors);
            self.last = Some((req.text.clone(), query));
            let known: HashSet<PathBuf> = unindexed.iter().cloned().collect();
            unindexed.extend(missing.into_iter().filter(|p| !known.contains(p)));
        }
        // A number that is in a file name asks for that photo. The model
        // would add whatever its digits happen to resemble.
        if words.by_number {
            meant.clear();
        }
        let named: HashSet<PathBuf> = words.named.iter().cloned().collect();
        let mut found = Matches {
            photos: ranked(words.named, meant, words.labelled),
            unindexed,
            folders: HashSet::new(),
            missing: listing.missing,
            unopened_months: listing.unopened_months,
        };
        if let Some(keys) = indexed {
            found.keep_current(&named, &keys);
        }
        Ok(found)
    }

    fn vector(&mut self, text: &str, model_dir: &Path) -> Result<Vec<f32>, String> {
        if let Some((_, vec)) = self.last.take().filter(|(last, _)| last == text) {
            return Ok(vec);
        }
        let encoder = match &mut self.encoder {
            Some(encoder) => encoder,
            slot => slot.insert(QueryEncoder::load(model_dir).map_err(|e| e.to_string())?),
        };
        encoder.embed(text).map_err(|e| e.to_string())
    }
}

impl Matches {
    /// Drop the photos whose files are gone, and those found by what they
    /// showed before their files changed, which are now unindexed. One of
    /// the `named` still has its name.
    fn keep_current(&mut self, named: &HashSet<PathBuf>, indexed: &HashMap<PathBuf, i64>) {
        let known: HashSet<PathBuf> = self.unindexed.iter().cloned().collect();
        let unindexed = &mut self.unindexed;
        self.photos.retain(|p| {
            let Some(now) = photo_key(p) else {
                return false;
            };
            if named.contains(p) || indexed.get(p) == Some(&now) {
                return true;
            }
            if !known.contains(p) {
                unindexed.push(p.clone());
            }
            false
        });
        let dirs: HashSet<&Path> = self.photos.iter().filter_map(|p| p.parent()).collect();
        self.folders = dirs.into_iter().filter_map(FolderKey::of).collect();
    }
}

struct ByWord {
    /// Photos the words name, in the order given.
    named: Vec<PathBuf>,
    /// Photos some of the words label, the surest first.
    labelled: Vec<PathBuf>,
    unlabelled: Vec<PathBuf>,
    /// Whether the photos named were asked for by a number.
    by_number: bool,
}

/// `labels` is the config to read labels under, on a computer that has them,
/// and `key` a photo's fingerprint. The names of the folders between one of
/// `roots` and a photo count as its own.
fn by_word(
    store: &SearchStore,
    text: &str,
    photos: &[PathBuf],
    roots: &[PathBuf],
    labels: Option<ConfigId>,
    key: impl Fn(&Path) -> Option<i64>,
) -> Result<ByWord, String> {
    let words = Words::new(text);
    let mut named = Vec::new();
    let mut labelled: Vec<(f32, PathBuf)> = Vec::new();
    let mut unlabelled = Vec::new();
    for photo in photos {
        let seen = match labels {
            Some(config) => {
                let found = store
                    .labels(photo, key(photo), config)
                    .map_err(|e| e.to_string())?;
                if found.is_none() {
                    unlabelled.push(photo.clone());
                }
                found.unwrap_or_default()
            }
            None => Vec::new(),
        };
        let name = crate::apple_photos::display_name(photo).unwrap_or_default();
        let below = roots.iter().find_map(|r| photo.strip_prefix(r).ok());
        let name = match below.and_then(Path::parent) {
            Some(dir) => dir.join(&*name).to_string_lossy().into_owned(),
            None => name.to_string(),
        };
        match words.hit(&name, &seen) {
            Some(Hit::Name) => named.push(photo.clone()),
            Some(Hit::Label(sure)) => labelled.push((sure, photo.clone())),
            None => {}
        }
    }
    labelled.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(ByWord {
        by_number: words.has_number() && !named.is_empty(),
        named,
        labelled: labelled.into_iter().map(|(_, p)| p).collect(),
        unlabelled,
    })
}

/// Photos asked for by name, then those of the same meaning, then those only
/// a label found. On the search prototype's 11 queries the meaning alone was
/// as good as any mix, so a label never moves what it found.
fn ranked(named: Vec<PathBuf>, meant: Vec<PathBuf>, labelled: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    named
        .into_iter()
        .chain(meant)
        .chain(labelled)
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

impl QueryPool {
    /// `None` when the worker could not start.
    pub fn new() -> Option<Self> {
        let worker = Mutex::new(Worker::default());
        let run = move |req: &QueryRequest| -> Result<Matches, String> {
            worker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .search(req)
        };
        let pool = WorkerPool::spawn("query", 1, || {}, run, |_| "the search panicked".into());
        (pool.workers() > 0).then_some(Self { pool })
    }

    pub fn submit(&mut self, req: QueryRequest) {
        self.pool.submit(req);
    }

    /// Each finished search's id and answer.
    pub fn poll(&mut self) -> Vec<(u64, Result<Matches, String>)> {
        self.pool
            .poll()
            .into_iter()
            .map(|(req, result)| (req.id, result))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::temp_folder;

    fn search(text: &str, catalog: &Path, photos: &[PathBuf]) -> Matches {
        Worker::default()
            .search(&QueryRequest {
                id: 1,
                text: text.into(),
                catalog_dir: catalog.into(),
                model_dir: None,
                scope: Scope::Photos(photos.into()),
            })
            .unwrap()
    }

    #[test]
    fn with_no_model_a_photo_is_found_by_name_and_by_label() {
        let (dir, catalog) = (temp_folder("by-word"), temp_folder("by-word-catalog"));
        let photos: Vec<PathBuf> = ["one.jpg", "dog.jpg", "three.jpg"]
            .iter()
            .map(|n| dir.join(n))
            .collect();
        for p in &photos {
            std::fs::write(p, b"x").unwrap();
        }
        let mut store = SearchStore::open(&catalog).unwrap();
        let labels = Configs::open(&store, false).unwrap().labels;
        if let Some(config) = labels {
            for (p, sure) in [(&photos[0], 0.5), (&photos[2], 0.9)] {
                let dog = [("dog".to_string(), sure)];
                store
                    .put_labels(p, photo_key(p).unwrap(), config, &dog)
                    .unwrap();
            }
        }
        let found = search("dogs", &catalog, &photos);
        if labels.is_some() {
            assert_eq!(found.photos, [photos[2].clone(), photos[0].clone()]);
            assert_eq!(found.unindexed, [photos[1].clone()]);
        } else {
            assert!(found.photos.is_empty() && found.unindexed.is_empty());
        }
        let found = search("dog", &catalog, &photos);
        assert_eq!(found.photos[0], photos[1], "the name goes first");
    }

    #[test]
    fn a_label_adds_photos_after_the_models_and_repeats_none() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            ranked(
                vec![p("name")],
                vec![p("best"), p("name"), p("next")],
                vec![p("next"), p("label")],
            ),
            [p("name"), p("best"), p("next"), p("label")]
        );
    }

    fn search_roots(text: &str, catalog: &Path, roots: &[&Path]) -> Matches {
        Worker::default()
            .search(&QueryRequest {
                id: 1,
                text: text.into(),
                catalog_dir: catalog.into(),
                model_dir: None,
                scope: Scope::Roots(roots.iter().map(|r| r.to_path_buf()).collect()),
            })
            .unwrap()
    }

    #[test]
    fn a_catalog_search_finds_photos_in_every_folder_and_says_which_are_missing() {
        let (dir, catalog) = (temp_folder("all"), temp_folder("all-catalog"));
        let (a, b) = (dir.join("a/Tokyo trip"), dir.join("b"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
        }
        for p in [a.join("1.jpg"), a.join("dog.jpg"), b.join("dog.jpg")] {
            std::fs::write(p, b"x").unwrap();
        }
        let (gone, away) = (dir.join("a"), dir.join("unplugged"));
        let found = search_roots("dog", &catalog, &[&gone, &b, &away]);
        let dogs: HashSet<_> = found.photos.iter().cloned().collect();
        assert_eq!(dogs, [a.join("dog.jpg"), b.join("dog.jpg")].into());
        assert_eq!(found.folders.len(), 2);
        assert_eq!(found.missing, [away]);
        let found = search_roots("tokyo dog", &catalog, &[&gone, &b]);
        assert_eq!(found.photos, [a.join("dog.jpg")], "a folder's name counts");
    }

    /// Without labels nothing here is found by what it shows.
    #[test]
    fn a_catalog_search_drops_what_changed_or_went_since_it_was_indexed() {
        let (dir, catalog) = (temp_folder("stale"), temp_folder("stale-catalog"));
        let paths: Vec<PathBuf> = ["1.jpg", "2.jpg", "3.jpg"]
            .iter()
            .map(|n| dir.join(n))
            .collect();
        let mut store = SearchStore::open(&catalog).unwrap();
        let Some(config) = Configs::open(&store, false).unwrap().labels else {
            return;
        };
        for p in &paths {
            std::fs::write(p, b"x").unwrap();
            let dog = [("dog".to_string(), 0.9)];
            let key = photo_key(p).unwrap();
            store.put_labels(p, key, config, &dog).unwrap();
        }
        std::fs::write(&paths[1], b"longer now").unwrap();
        std::fs::remove_file(&paths[2]).unwrap();
        let found = search_roots("dog", &catalog, &[&dir]);
        assert_eq!(found.photos, [paths[0].clone()]);
        assert_eq!(found.unindexed, [paths[1].clone()]);
    }
}
