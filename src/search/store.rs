// SPDX-License-Identifier: MIT OR Apache-2.0
//! The catalog's search index, `search.sqlite` in the catalog directory. It
//! holds one vector and one set of labels per photo per model, keyed by the photo's path and a
//! fingerprint of its file, so a photo edited outside the app is indexed
//! again.
//!
//! A photo's labels are one row, so a photo with none is told from one not
//! looked at yet.
//!
//! Every model, prompt or setting that produced a row has a row of its own in
//! `config`, which never changes. A new model is a new config, and a photo
//! with no row under the config in use is stale.
//!
//! A photo that could not be read has a row in `failure` instead, so a run
//! over the whole catalog passes it by until its file changes.
//!
//! The index is derived data: a file that fails to open as a database is
//! moved aside and an empty one made in its place.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::search::keyword::Label;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, TransactionBehavior};

pub const FILE_NAME: &str = "search.sqlite";

/// The schema this code writes, in `PRAGMA user_version`.
const SCHEMA: i64 = 3;
/// How long to wait for another connection's write.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Io(std::io::Error),
    /// A path that isn't valid UTF-8 can't be a key in the index.
    PathNotUtf8(PathBuf),
    /// The file is from a newer LightPhotos.
    NewerSchema(i64),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "search index: {e}"),
            StoreError::Io(e) => write!(f, "search index: {e}"),
            StoreError::PathNotUtf8(p) => {
                write!(f, "{} has a name the index can't hold", p.display())
            }
            StoreError::NewerSchema(v) => {
                write!(
                    f,
                    "the search index was made by a newer LightPhotos (schema {v})"
                )
            }
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

/// A model, prompt or setting, as stored in `config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigId(i64);

/// A photo and its unit vector, or a wide photo's several, end to end.
pub type PhotoVector = (PathBuf, Vec<f32>);

pub struct SearchStore {
    conn: Connection,
}

impl SearchStore {
    /// Opens `<catalog_dir>/search.sqlite`, making it when missing. A file
    /// that isn't a database we can read is moved aside to
    /// `search.sqlite.bad-<unix secs>` and a new one started.
    pub fn open(catalog_dir: &Path) -> Result<Self, StoreError> {
        let file = catalog_dir.join(FILE_NAME);
        match Self::open_file(&file) {
            Err(StoreError::Sql(e)) if is_unreadable(&e) => {
                let secs = std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let mut aside = file.clone().into_os_string();
                aside.push(format!(".bad-{secs}"));
                std::fs::rename(&file, &aside).map_err(StoreError::Io)?;
                for ext in ["-wal", "-shm"] {
                    let mut side = file.clone().into_os_string();
                    side.push(ext);
                    let _ = crate::paths::remove_if_present(Path::new(&side));
                }
                Self::open_file(&file)
            }
            other => other,
        }
    }

    fn open_file(file: &Path) -> Result<Self, StoreError> {
        let mut conn = Connection::open(file)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // SQLite doesn't wait out `BUSY_TIMEOUT` when two connections make a
        // new file WAL at once; the loser fails right away.
        let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
        loop {
            match conn.pragma_update(None, "journal_mode", "WAL") {
                Err(e)
                    if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => break other?,
            }
        }
        conn = Self::migrated(conn)?;
        Ok(Self { conn })
    }

    #[cfg(test)]
    fn in_memory() -> Self {
        Self {
            conn: Self::migrated(Connection::open_in_memory().unwrap()).unwrap(),
        }
    }

    fn migrated(mut conn: Connection) -> Result<Connection, StoreError> {
        let version_of = |conn: &Connection| -> Result<i64, rusqlite::Error> {
            conn.pragma_query_value(None, "user_version", |r| r.get(0))
        };
        let version = version_of(&conn)?;
        if version > SCHEMA {
            return Err(StoreError::NewerSchema(version));
        }
        if version < SCHEMA {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Asked again under the lock: another connection may have just
            // migrated it.
            let version = version_of(&tx)?;
            if version < 1 {
                tx.execute_batch(
                    "CREATE TABLE config (
                         id INTEGER PRIMARY KEY,
                         kind TEXT NOT NULL,
                         model TEXT NOT NULL,
                         params TEXT NOT NULL,
                         UNIQUE (kind, model, params));
                     CREATE TABLE photo (
                         id INTEGER PRIMARY KEY,
                         path TEXT NOT NULL UNIQUE,
                         key INTEGER NOT NULL);
                     CREATE TABLE embedding (
                         photo_id INTEGER NOT NULL REFERENCES photo(id) ON DELETE CASCADE,
                         config_id INTEGER NOT NULL REFERENCES config(id),
                         vec BLOB NOT NULL,
                         PRIMARY KEY (photo_id, config_id));",
                )?;
            }
            if version < 2 {
                tx.execute_batch(
                    "CREATE TABLE failure (
                         photo_id INTEGER NOT NULL REFERENCES photo(id) ON DELETE CASCADE,
                         config_id INTEGER NOT NULL REFERENCES config(id),
                         PRIMARY KEY (photo_id, config_id));",
                )?;
            }
            if version < 3 {
                tx.execute_batch(
                    "CREATE TABLE labels (
                         photo_id INTEGER NOT NULL REFERENCES photo(id) ON DELETE CASCADE,
                         config_id INTEGER NOT NULL REFERENCES config(id),
                         list TEXT NOT NULL,
                         PRIMARY KEY (photo_id, config_id));",
                )?;
            }
            if version < SCHEMA {
                tx.pragma_update(None, "user_version", SCHEMA)?;
            }
            tx.commit()?;
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Losing the last few rows to a power cut costs indexing them again.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(conn)
    }

    /// A transaction that will write. It takes the write lock at once,
    /// waiting its turn; one that reads first can fail when it turns to
    /// writing.
    fn write(&mut self) -> Result<rusqlite::Transaction<'_>, rusqlite::Error> {
        self.conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }

    /// The id of a model configuration, made on first use.
    pub fn config(&self, kind: &str, model: &str, params: &str) -> Result<ConfigId, StoreError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO config (kind, model, params) VALUES (?1, ?2, ?3)",
            params![kind, model, params],
        )?;
        let id = self.conn.query_row(
            "SELECT id FROM config WHERE kind = ?1 AND model = ?2 AND params = ?3",
            params![kind, model, params],
            |r| r.get(0),
        )?;
        Ok(ConfigId(id))
    }

    /// Those of `photos` that lack a result under some of `configs` for the
    /// file as it is now, whose fingerprint `key` gives. A photo whose file
    /// can't be read counts as stale; indexing it will say why.
    pub fn stale(
        &self,
        photos: &[PathBuf],
        configs: &[ConfigId],
        key: impl Fn(&Path) -> Option<i64>,
    ) -> Result<Vec<PathBuf>, StoreError> {
        self.without_row(
            photos,
            configs,
            key,
            "SELECT p.key FROM photo p WHERE p.path = ?1 AND (
                 EXISTS (SELECT 1 FROM embedding WHERE photo_id = p.id AND config_id = ?2)
                 OR EXISTS (SELECT 1 FROM labels WHERE photo_id = p.id AND config_id = ?2))",
        )
    }

    /// [`stale`](Self::stale), less those that failed as their files are now.
    pub fn untried(
        &self,
        photos: &[PathBuf],
        configs: &[ConfigId],
        key: impl Fn(&Path) -> Option<i64>,
    ) -> Result<Vec<PathBuf>, StoreError> {
        self.without_row(
            photos,
            configs,
            key,
            "SELECT p.key FROM photo p WHERE p.path = ?1 AND (
                 EXISTS (SELECT 1 FROM embedding WHERE photo_id = p.id AND config_id = ?2)
                 OR EXISTS (SELECT 1 FROM labels WHERE photo_id = p.id AND config_id = ?2)
                 OR EXISTS (SELECT 1 FROM failure WHERE photo_id = p.id AND config_id = ?2))",
        )
    }

    /// Those of `photos` for which `sql` finds no key under one of `configs`,
    /// or one that isn't the file's now.
    fn without_row(
        &self,
        photos: &[PathBuf],
        configs: &[ConfigId],
        key: impl Fn(&Path) -> Option<i64>,
        sql: &str,
    ) -> Result<Vec<PathBuf>, StoreError> {
        if configs.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = self.conn.prepare_cached(sql)?;
        let mut out = Vec::new();
        for photo in photos {
            let (Some(path), Some(now)) = (photo.to_str(), key(photo)) else {
                out.push(photo.clone());
                continue;
            };
            for config in configs {
                let stored: Option<i64> = query
                    .query_row(params![path, config.0], |r| r.get(0))
                    .optional()?;
                if stored != Some(now) {
                    out.push(photo.clone());
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Store `photo`'s vector under `config`, for the file as it was when
    /// `key` was taken. A changed file drops the photo's other rows, since
    /// they describe the old pixels.
    pub fn put_vector(
        &mut self,
        photo: &Path,
        key: i64,
        config: ConfigId,
        vec: &[f32],
    ) -> Result<(), StoreError> {
        let blob: Vec<u8> = vec.iter().flat_map(|x| x.to_le_bytes()).collect();
        let tx = self.write()?;
        let id = photo_row(&tx, photo, key)?;
        tx.execute(
            "DELETE FROM failure WHERE photo_id = ?1 AND config_id = ?2",
            params![id, config.0],
        )?;
        // A search reads one config, so an older one's vector is dead weight.
        tx.execute(
            "DELETE FROM embedding WHERE photo_id = ?1 AND config_id <> ?2",
            params![id, config.0],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO embedding (photo_id, config_id, vec) VALUES (?1, ?2, ?3)",
            params![id, config.0, blob],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store `photo`'s labels under `config`, as [`put_vector`](Self::put_vector)
    /// does its vector.
    pub fn put_labels(
        &mut self,
        photo: &Path,
        key: i64,
        config: ConfigId,
        labels: &[Label],
    ) -> Result<(), StoreError> {
        let list: Vec<String> = labels
            .iter()
            .map(|(name, sure)| format!("{name}={sure:.3}"))
            .collect();
        let tx = self.write()?;
        let id = photo_row(&tx, photo, key)?;
        tx.execute(
            "DELETE FROM failure WHERE photo_id = ?1 AND config_id = ?2",
            params![id, config.0],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO labels (photo_id, config_id, list) VALUES (?1, ?2, ?3)",
            params![id, config.0, list.join(" ")],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// `photo`'s labels under `config`. `None` when it has not been looked at
    /// as its file is now, by its fingerprint `key`.
    pub fn labels(
        &self,
        photo: &Path,
        key: Option<i64>,
        config: ConfigId,
    ) -> Result<Option<Vec<Label>>, StoreError> {
        let Some(path) = photo.to_str() else {
            return Ok(None);
        };
        let row: Option<(i64, String)> = self
            .conn
            .prepare_cached(
                "SELECT p.key, l.list FROM photo p JOIN labels l ON l.photo_id = p.id
                 WHERE p.path = ?1 AND l.config_id = ?2",
            )?
            .query_row(params![path, config.0], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row
            .filter(|(stored, _)| Some(*stored) == key)
            .map(|(_, list)| {
                list.split(' ')
                    .filter_map(|l| {
                        let (name, sure) = l.split_once('=')?;
                        Some((name.to_string(), sure.parse().ok()?))
                    })
                    .collect()
            }))
    }

    /// Every photo's fingerprint, as its file was when it was last indexed.
    pub fn keys(&self) -> Result<HashMap<PathBuf, i64>, StoreError> {
        let mut query = self.conn.prepare_cached("SELECT path, key FROM photo")?;
        let rows = query.query_map([], |r| {
            Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Note that `photo`'s file, as it was when `key` was taken, could not
    /// be read for `config`.
    pub fn put_failure(
        &mut self,
        photo: &Path,
        key: i64,
        config: ConfigId,
    ) -> Result<(), StoreError> {
        let tx = self.write()?;
        let id = photo_row(&tx, photo, key)?;
        tx.execute(
            "INSERT OR IGNORE INTO failure (photo_id, config_id) VALUES (?1, ?2)",
            params![id, config.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Drop the rows of photos that were directly in `dir` and are gone.
    /// `listed` is what the folder holds now. A row goes only when its file
    /// is confirmed missing, so an unreadable one keeps its row.
    pub fn prune(&mut self, dir: &Path, listed: &[PathBuf]) -> Result<usize, StoreError> {
        let Some(name) = dir.to_str() else {
            return Ok(0);
        };
        let sep = std::path::MAIN_SEPARATOR;
        // Every path below `dir`: from `dir/` up to the next byte's `dir0`.
        let from = format!("{}{sep}", name.trim_end_matches(sep));
        let mut to = from.clone();
        to.pop();
        to.push(char::from(sep as u8 + 1));
        let listed: std::collections::HashSet<&Path> =
            listed.iter().map(PathBuf::as_path).collect();
        let gone: Vec<String> = self
            .conn
            .prepare_cached("SELECT path FROM photo WHERE path > ?1 AND path < ?2")?
            .query_map(params![from, to], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|p| {
                let path = Path::new(p);
                path.parent() == Some(dir)
                    && !listed.contains(path)
                    && std::fs::symlink_metadata(path)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            })
            .collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let tx = self.write()?;
        for path in &gone {
            tx.execute("DELETE FROM photo WHERE path = ?1", params![path])?;
        }
        tx.commit()?;
        Ok(gone.len())
    }

    /// The vectors under `config` of those `photos` whose file is as it was
    /// when it was indexed, by the fingerprint `key` gives, then the photos
    /// with none. A row whose blob isn't vectors of `dim` floats counts as none:
    /// it can only come from a damaged file.
    pub fn vectors(
        &self,
        photos: &[PathBuf],
        config: ConfigId,
        dim: usize,
        key: impl Fn(&Path) -> Option<i64>,
    ) -> Result<(Vec<PhotoVector>, Vec<PathBuf>), StoreError> {
        let mut query = self.conn.prepare_cached(
            "SELECT p.key, e.vec FROM photo p JOIN embedding e ON e.photo_id = p.id
             WHERE p.path = ?1 AND e.config_id = ?2",
        )?;
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for photo in photos {
            let row: Option<(i64, Vec<u8>)> = match photo.to_str() {
                Some(path) => query
                    .query_row(params![path, config.0], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?,
                None => None,
            };
            match row {
                Some((stored, blob))
                    if !blob.is_empty()
                        && blob.len().is_multiple_of(dim.saturating_mul(4))
                        && key(photo) == Some(stored) =>
                {
                    let vec = blob
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b))
                        .collect();
                    found.push((photo.clone(), vec));
                }
                _ => missing.push(photo.clone()),
            }
        }
        Ok((found, missing))
    }
}

/// The id of `photo`'s row, made if missing. A changed file drops the
/// photo's other rows, since they describe the old pixels.
fn photo_row(tx: &rusqlite::Transaction, photo: &Path, key: i64) -> Result<i64, StoreError> {
    let path = photo
        .to_str()
        .ok_or_else(|| StoreError::PathNotUtf8(photo.to_path_buf()))?;
    let old: Option<(i64, i64)> = tx
        .query_row(
            "SELECT id, key FROM photo WHERE path = ?1",
            params![path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match old {
        Some((id, old_key)) => {
            if old_key != key {
                tx.execute("DELETE FROM embedding WHERE photo_id = ?1", params![id])?;
                tx.execute("DELETE FROM labels WHERE photo_id = ?1", params![id])?;
                tx.execute("DELETE FROM failure WHERE photo_id = ?1", params![id])?;
                tx.execute("UPDATE photo SET key = ?1 WHERE id = ?2", params![key, id])?;
            }
            Ok(id)
        }
        None => {
            tx.execute(
                "INSERT INTO photo (path, key) VALUES (?1, ?2)",
                params![path, key],
            )?;
            Ok(tx.last_insert_rowid())
        }
    }
}

fn is_unreadable(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

/// A fingerprint of `photo`'s file as it is now: its modified time and size.
/// `None` when it can't be read. `len` maps the size to the one to count,
/// for a file whose size changes while the photo stays the same.
pub fn file_key(photo: &Path, len: impl Fn(u64) -> u64) -> Option<i64> {
    let meta = std::fs::metadata(photo).ok()?;
    let mtime_ms = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    let mut h = crate::hash::Fnv1a::new();
    h.write(b"lightphotos-search-v1");
    h.write(&mtime_ms.to_le_bytes());
    h.write(&len(meta.len()).to_le_bytes());
    // SQLite integers are signed; the bits are what matter.
    Some(h.finish() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(photo: &Path) -> Option<i64> {
        file_key(photo, |len| len)
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lp-search-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn photo(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn a_stored_vector_reads_back_and_the_photo_is_no_longer_stale() {
        let s = scratch("roundtrip");
        let a = photo(&s.0, "a.jpg", b"aaaa");
        let b = photo(&s.0, "b.jpg", b"bbbb");
        let mut store = SearchStore::in_memory();
        let siglip = store.config("vector", "siglip2", "{}").unwrap();
        assert_eq!(
            store
                .stale(&[a.clone(), b.clone()], &[siglip], key)
                .unwrap(),
            vec![a.clone(), b.clone()]
        );
        store
            .put_vector(&a, key(&a).unwrap(), siglip, &[0.6, 0.8])
            .unwrap();
        assert_eq!(
            store
                .stale(&[a.clone(), b.clone()], &[siglip], key)
                .unwrap(),
            vec![b.clone()]
        );
        let c = s.0.join("missing.jpg");
        assert_eq!(
            store
                .vectors(&[a.clone(), b.clone(), c.clone()], siglip, 2, key)
                .unwrap(),
            (vec![(a, vec![0.6, 0.8])], vec![b, c])
        );
    }

    #[test]
    fn a_changed_file_or_another_model_is_stale() {
        let s = scratch("stale");
        let a = photo(&s.0, "a.jpg", b"aaaa");
        let mut store = SearchStore::in_memory();
        let siglip = store.config("vector", "siglip2", "{}").unwrap();
        let other = store.config("vector", "siglip2-large", "{}").unwrap();
        assert_ne!(siglip, other);
        assert_eq!(store.config("vector", "siglip2", "{}").unwrap(), siglip);
        store
            .put_vector(&a, key(&a).unwrap(), siglip, &[1.0])
            .unwrap();
        assert_eq!(
            store
                .stale(std::slice::from_ref(&a), &[other], key)
                .unwrap(),
            vec![a.clone()]
        );
        std::fs::write(&a, b"a longer file").unwrap();
        assert_eq!(
            store
                .stale(std::slice::from_ref(&a), &[siglip], key)
                .unwrap(),
            vec![a]
        );
    }

    #[test]
    fn storing_a_changed_file_drops_its_rows_for_the_old_pixels() {
        let mut store = SearchStore::in_memory();
        let one = store.config("vector", "one", "{}").unwrap();
        let two = store.config("vector", "two", "{}").unwrap();
        let p = Path::new("/photos/a.jpg");
        let all = [p.to_path_buf()];
        store.put_vector(p, 1, one, &[1.0]).unwrap();
        store.put_vector(p, 1, two, &[1.0]).unwrap();
        store.put_vector(p, 2, one, &[0.5]).unwrap();
        assert_eq!(
            store.vectors(&all, one, 1, |_| Some(2)).unwrap().0,
            vec![(p.to_path_buf(), vec![0.5])]
        );
        assert_eq!(store.vectors(&all, two, 1, |_| Some(2)).unwrap().1, all);
    }

    #[test]
    fn a_blob_of_the_wrong_length_is_skipped() {
        let mut store = SearchStore::in_memory();
        let c = store.config("vector", "m", "{}").unwrap();
        store
            .put_vector(Path::new("/p/a.jpg"), 1, c, &[1.0, 2.0, 3.0])
            .unwrap();
        let all = [PathBuf::from("/p/a.jpg")];
        let (found, missing) = store.vectors(&all, c, 2, |_| Some(1)).unwrap();
        assert!(found.is_empty());
        assert_eq!(missing, all);
    }

    #[test]
    fn a_vector_of_a_file_changed_since_is_left_out() {
        let s = scratch("vectors-stale");
        let a = photo(&s.0, "a.jpg", b"aaaa");
        let mut store = SearchStore::in_memory();
        let c = store.config("vector", "m", "{}").unwrap();
        store.put_vector(&a, key(&a).unwrap(), c, &[1.0]).unwrap();
        std::fs::write(&a, b"a longer file").unwrap();
        let all = [a];
        let (found, missing) = store.vectors(&all, c, 1, key).unwrap();
        assert!(found.is_empty());
        assert_eq!(missing, all);
    }

    #[test]
    fn a_damaged_file_is_moved_aside_and_a_new_index_made() {
        let s = scratch("corrupt");
        std::fs::write(
            s.0.join(FILE_NAME),
            b"this is not a database, not even close.....",
        )
        .unwrap();
        let store = SearchStore::open(&s.0).unwrap();
        store.config("vector", "m", "{}").unwrap();
        let aside = std::fs::read_dir(&s.0)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("search.sqlite.bad-")
            });
        assert!(aside, "the damaged file was kept for inspection");
    }

    #[test]
    fn an_index_from_a_newer_version_is_refused_not_overwritten() {
        let s = scratch("newer");
        {
            let conn = Connection::open(s.0.join(FILE_NAME)).unwrap();
            conn.pragma_update(None, "user_version", 99).unwrap();
        }
        assert!(matches!(
            SearchStore::open(&s.0),
            Err(StoreError::NewerSchema(99))
        ));
    }

    #[test]
    fn the_index_survives_reopening() {
        let s = scratch("reopen");
        let p = Path::new("/p/a.jpg");
        {
            let mut store = SearchStore::open(&s.0).unwrap();
            let c = store.config("vector", "m", "{}").unwrap();
            store.put_vector(p, 7, c, &[1.0]).unwrap();
        }
        let store = SearchStore::open(&s.0).unwrap();
        let c = store.config("vector", "m", "{}").unwrap();
        assert_eq!(
            store
                .vectors(&[p.to_path_buf()], c, 1, |_| Some(7))
                .unwrap()
                .0,
            vec![(p.to_path_buf(), vec![1.0])]
        );
    }

    #[test]
    fn a_photo_that_failed_is_passed_by_until_its_file_changes() {
        let s = scratch("failed");
        let a = photo(&s.0, "a.jpg", b"aaaa");
        let all = [a.clone()];
        let mut store = SearchStore::in_memory();
        let c = store.config("vector", "m", "{}").unwrap();
        store.put_failure(&a, key(&a).unwrap(), c).unwrap();
        assert!(store.untried(&all, &[c], key).unwrap().is_empty());
        assert_eq!(
            store.stale(&all, &[c], key).unwrap(),
            all,
            "a pick tries it"
        );
        std::fs::write(&a, b"mended file").unwrap();
        assert_eq!(store.untried(&all, &[c], key).unwrap(), all);
        store.put_vector(&a, key(&a).unwrap(), c, &[1.0]).unwrap();
        assert!(store.untried(&all, &[c], key).unwrap().is_empty());
    }

    #[test]
    fn pruning_drops_only_missing_photos_of_that_folder() {
        let s = scratch("prune");
        let kept = photo(&s.0, "kept.jpg", b"a");
        let sub = s.0.join("sub");
        let paths = [
            kept.clone(),
            s.0.join("gone.jpg"),
            sub.join("unplugged.jpg"),
        ];
        let mut store = SearchStore::in_memory();
        let c = store.config("vector", "m", "{}").unwrap();
        for p in &paths {
            store.put_vector(p, 1, c, &[1.0]).unwrap();
        }
        // `kept` is on disk but left out of the listing.
        assert_eq!(store.prune(&s.0, &[]).unwrap(), 1);
        let (found, missing) = store.vectors(&paths, c, 1, |_| Some(1)).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(missing, [s.0.join("gone.jpg")]);
    }

    #[test]
    fn an_index_from_schema_1_keeps_its_vectors() {
        let s = scratch("schema-1");
        let p = Path::new("/p/a.jpg");
        {
            let mut store = SearchStore::open(&s.0).unwrap();
            let c = store.config("vector", "m", "{}").unwrap();
            store.put_vector(p, 7, c, &[1.0]).unwrap();
            store
                .conn
                .execute_batch("DROP TABLE failure; DROP TABLE labels; PRAGMA user_version = 1;")
                .unwrap();
        }
        let mut store = SearchStore::open(&s.0).unwrap();
        let c = store.config("vector", "m", "{}").unwrap();
        let all = [p.to_path_buf()];
        assert_eq!(store.vectors(&all, c, 1, |_| Some(7)).unwrap().0.len(), 1);
        store.put_failure(Path::new("/p/b.jpg"), 1, c).unwrap();
        store.put_labels(p, 7, c, &[]).unwrap();
    }

    #[test]
    fn labels_read_back_and_go_when_the_file_changes() {
        let mut store = SearchStore::in_memory();
        let (words, model) = (
            store.config("labels", "m", "{}").unwrap(),
            store.config("vector", "m", "{}").unwrap(),
        );
        let p = Path::new("/p/a.jpg");
        let all = [p.to_path_buf()];
        let sky = vec![("blue_sky".to_string(), 0.9)];
        let now = |k| move |_: &Path| Some(k);
        store.put_labels(p, 1, words, &sky).unwrap();
        assert_eq!(store.labels(p, Some(1), words).unwrap(), Some(sky));
        assert_eq!(store.labels(p, Some(2), words).unwrap(), None);
        assert!(store.untried(&all, &[words], now(1)).unwrap().is_empty());
        assert_eq!(
            store.untried(&all, &[words, model], now(1)).unwrap(),
            all,
            "it still lacks its vector"
        );
        store.put_vector(p, 2, model, &[1.0]).unwrap();
        assert_eq!(store.labels(p, Some(2), words).unwrap(), None);
        store.put_labels(p, 2, words, &[]).unwrap();
        assert_eq!(
            store.labels(p, Some(2), words).unwrap(),
            Some(Vec::new()),
            "looked at, and nothing seen"
        );
        assert!(store
            .stale(&all, &[words, model], now(2))
            .unwrap()
            .is_empty());
    }

    /// The two walks, the search worker and a second window can all open a
    /// new catalog's index at the same moment, and write to it.
    #[test]
    fn many_can_open_and_write_a_new_index_at_once() {
        for round in 0..20 {
            let s = scratch(&format!("race-{round}"));
            let start = std::sync::Barrier::new(6);
            std::thread::scope(|scope| {
                for n in 0..6 {
                    let (dir, start) = (&s.0, &start);
                    scope.spawn(move || {
                        start.wait();
                        let mut store = SearchStore::open(dir).unwrap();
                        let c = store.config("vector", "m", "{}").unwrap();
                        for i in 0..10 {
                            let path = format!("/p/{n}-{i}.jpg");
                            store.put_vector(Path::new(&path), 1, c, &[1.0]).unwrap();
                        }
                    });
                }
            });
        }
    }
}
