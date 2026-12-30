// SPDX-License-Identifier: MIT OR Apache-2.0

//! Indexes every photo of the catalog for search, while the user is not
//! busy, and gently while they only look around. `jobs::library` walks the
//! catalog's folders for photos the index lacks, and this hands them to the
//! index workers, the open folder's first.
//!
//! It is no batch: a batch holds the open undo step and is waited for, and
//! this can run for hours. So it wakes the frame loop itself, through
//! [`App::auto_index_wake_at`], and `batch_running` never counts it.

use super::*;

use std::time::Duration;

use crate::jobs::index::{IndexError, IndexOutcome, LABELS_OFFERED};
use crate::jobs::library::{Event, Found, Scope, Walk};

/// How long the user must leave the app alone for full speed.
const QUIET: Duration = Duration::from_secs(5);
/// How long after a key, a scroll or a pinch indexing stands still, so that
/// what it moves on screen has the GPU to itself.
const STILL: Duration = Duration::from_millis(500);
/// The rest between two photos at the gentle pace.
const GENTLE_GAP: Duration = Duration::from_millis(100);
/// A pause this long gives the model's memory back.
const KEEP_MODEL: Duration = Duration::from_secs(60);
/// How often to check what no event reports: the power source, and whether
/// another window still indexes the catalog.
const RECHECK: Duration = Duration::from_secs(30);
/// Coming back to the window after this long looks for new photos.
const WALK_AGAIN: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(30);
/// The model failing on this many photos in a row stops the run.
const MAX_MODEL_ERRORS: u32 = 3;

const ON_PREF: &str = "auto_index";
/// Set when the user turned down the model download this asked for.
const DECLINED_PREF: &str = "auto_index_declined";
/// Held by the one window that indexes a catalog on its own.
const LOCK_FILE: &str = "search.lock";

/// Why automatic indexing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pause {
    Off,
    OtherWindow,
    /// Without the model there is nothing to work out on this system.
    NoModel,
    /// The model would not run, or the index would not open.
    Failed,
    Battery,
    /// The user is working, or the app is on something they asked for.
    Working,
}

/// How fast automatic indexing goes when nothing holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pace {
    /// Every worker.
    Full,
    /// One photo at a time with a rest between, while the user looks around.
    Gentle,
}

/// What the user just did, by what it asks of the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The pointer moved.
    Light,
    /// A key, a scroll or a pinch, which changes much of the screen.
    Heavy,
    ButtonDown,
    ButtonUp,
}

struct Conditions {
    on: bool,
    ours: bool,
    /// Whether anything can be worked out without the model, or it is here.
    able: bool,
    failed: bool,
    on_battery: bool,
    app_at_rest: bool,
    since_input: Duration,
    since_heavy: Duration,
    /// A mouse button is down, as in a slider drag or a pan.
    button_held: bool,
}

impl Conditions {
    /// The pace, or the first reason to wait, those the user can act on ahead
    /// of those that pass.
    fn pace(&self) -> Result<Pace, Pause> {
        let held = [
            (!self.on, Pause::Off),
            (!self.ours, Pause::OtherWindow),
            (!self.able, Pause::NoModel),
            (self.failed, Pause::Failed),
            (self.on_battery, Pause::Battery),
            (
                !self.app_at_rest || self.button_held || self.since_heavy < STILL,
                Pause::Working,
            ),
        ]
        .into_iter()
        .find_map(|(holds, why)| holds.then_some(why));
        match held {
            Some(why) => Err(why),
            None if self.since_input < QUIET => Ok(Pace::Gentle),
            None => Ok(Pace::Full),
        }
    }
}

/// The photos still to index, by folder, in the order the walk found them.
#[derive(Default)]
struct Backlog {
    order: VecDeque<PathBuf>,
    folders: HashMap<PathBuf, VecDeque<PathBuf>>,
    len: usize,
}

impl Backlog {
    /// Make `todo` what `dir` has left.
    fn set(&mut self, dir: &Path, todo: VecDeque<PathBuf>) {
        self.len += todo.len();
        let old = if todo.is_empty() {
            self.folders.remove(dir)
        } else {
            self.folders.insert(dir.to_path_buf(), todo)
        };
        match old {
            Some(old) => self.len -= old.len(),
            None if self.folders.contains_key(dir) => self.order.push_back(dir.to_path_buf()),
            None => {}
        }
    }

    /// The next photo: from `first` while it has any, then by folder.
    fn take(&mut self, first: Option<&Path>) -> Option<PathBuf> {
        if let Some(photo) = first.and_then(|dir| self.take_from(dir)) {
            return Some(photo);
        }
        while let Some(dir) = self.order.front().cloned() {
            if let Some(photo) = self.take_from(&dir) {
                return Some(photo);
            }
            self.order.pop_front();
        }
        None
    }

    fn take_from(&mut self, dir: &Path) -> Option<PathBuf> {
        let todo = self.folders.get_mut(dir)?;
        let photo = todo.pop_front()?;
        self.len -= 1;
        if todo.is_empty() {
            self.folders.remove(dir);
        }
        Some(photo)
    }

    fn retain(&mut self, keep: impl Fn(&Path) -> bool) {
        self.folders.retain(|dir, _| keep(dir));
        self.len = self.folders.values().map(VecDeque::len).sum();
    }
}

/// How far indexing is, for Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutoIndexStatus {
    /// Whether the walk is still finding photos.
    pub(crate) looking: bool,
    pub(crate) left: usize,
    pub(crate) total: usize,
    /// Photos whose contents are not on this computer.
    pub(crate) away: usize,
    pub(crate) pause: Option<Pause>,
}

pub(crate) struct AutoIndex {
    /// Set by the launch, so a test or a drive run indexes nothing unasked.
    started: bool,
    on: bool,
    declined: bool,
    /// The catalog and roots the last whole walk was for, and whether the
    /// model was here, since without it a photo lacks less.
    walked: Option<(PathBuf, Vec<PathBuf>, bool)>,
    walked_at: Instant,
    /// The whole walk under way, and the folders it has seen.
    walk: Option<(Walk, HashSet<PathBuf>)>,
    /// The open folder's own walk, so its new photos come first.
    folder_walk: Option<Walk>,
    folder: Option<PathBuf>,
    backlog: Backlog,
    /// Each folder's photos, and how many are away.
    counts: HashMap<PathBuf, (usize, usize)>,
    in_flight: HashSet<PathBuf>,
    /// Photos were indexed since the catalog search on show last ran.
    search_behind: bool,
    model_errors: u32,
    failed: bool,
    lock: Option<std::fs::File>,
    last_input: Instant,
    last_heavy: Instant,
    button_held: bool,
    /// When the last photo landed.
    landed_at: Instant,
    /// The answers that take a system call, and when they were asked for.
    checked: Option<(Instant, Checked)>,
    pause: Option<Pause>,
    paused_at: Option<Instant>,
    wake_at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Checked {
    on_battery: bool,
    ours: bool,
}

impl Default for AutoIndex {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            started: false,
            on: true,
            declined: false,
            walked: None,
            walked_at: now,
            walk: None,
            folder_walk: None,
            folder: None,
            backlog: Backlog::default(),
            counts: HashMap::new(),
            in_flight: HashSet::new(),
            search_behind: false,
            model_errors: 0,
            failed: false,
            lock: None,
            last_input: now,
            last_heavy: now,
            button_held: false,
            landed_at: now,
            checked: None,
            pause: None,
            paused_at: None,
            wake_at: None,
        }
    }
}

impl AutoIndex {
    /// Whether another photo may go to the workers now.
    fn may_submit(&self, pace: Pace, now: Instant) -> bool {
        match pace {
            Pace::Full => true,
            Pace::Gentle => {
                self.in_flight.is_empty() && now.duration_since(self.landed_at) >= GENTLE_GAP
            }
        }
    }
}

pub(super) fn save_flag(key: &str, on: bool) {
    // A test must never write the developer's own settings.
    if cfg!(test) {
        return;
    }
    if let Err(e) = crate::persist::prefs::save(key, if on { "on" } else { "off" }) {
        eprintln!("[search] could not save {key}: {e}");
    }
}

/// The lock that lets this window index the catalog in `dir`. `None` while
/// another holds it. A volume without file locks gives it to every window,
/// which costs double work and nothing else.
fn take_lock(dir: &Path) -> Option<std::fs::File> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .ok()?;
    match file.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => None,
        Ok(()) | Err(std::fs::TryLockError::Error(_)) => Some(file),
    }
}

impl App {
    /// Begin asking about Search and indexing the catalog, as the user chose.
    pub(crate) fn start_auto_index(&mut self) {
        self.load_search_choice();
        let is = |key: &str, want: &str| {
            crate::persist::prefs::load(key).is_some_and(|v| v.trim() == want)
        };
        self.auto_index.started = super::SEARCH_OFFERED;
        self.auto_index.on = !is(ON_PREF, "off");
        self.auto_index.declined = is(DECLINED_PREF, "on");
    }

    pub(crate) fn auto_index_on(&self) -> bool {
        self.auto_index.on
    }

    pub(crate) fn set_auto_index(&mut self, on: bool) {
        save_flag(ON_PREF, on);
        self.auto_index.on = on;
        self.auto_index.failed = false;
        // Turning it on is a yes to being asked for the model again.
        self.set_auto_index_declined(false);
        self.look_again_for_photos();
        self.request_redraw();
    }

    /// Drop the walks under way and start over, if indexing is on: folders
    /// may have changed while it was off.
    pub(super) fn look_again_for_photos(&mut self) {
        self.auto_index.walked = None;
        self.auto_index.walk = None;
        self.auto_index.folder_walk = None;
    }

    fn auto_index_wanted(&self) -> bool {
        self.search_on() && self.auto_index.on
    }

    /// Whether a question may come up unasked: the user has paused, in the
    /// Grid, with no dialog or form open.
    fn may_ask_unprompted(&self, at_rest: bool) -> bool {
        at_rest
            && self.auto_index.last_input.elapsed() >= QUIET
            && self.mode == ViewMode::Grid
            && self.input_blocker().is_none()
            && !self.show_help
            && !self.export_form_open()
    }

    pub(super) fn set_auto_index_declined(&mut self, declined: bool) {
        if self.auto_index.declined != declined {
            save_flag(DECLINED_PREF, declined);
            self.auto_index.declined = declined;
        }
    }

    pub(crate) fn auto_index_status(&self) -> AutoIndexStatus {
        let auto = &self.auto_index;
        let (total, away) = auto
            .counts
            .values()
            .fold((0, 0), |(t, a), (photos, away)| (t + photos, a + away));
        AutoIndexStatus {
            looking: auto.walk.is_some(),
            left: auto.backlog.len + auto.in_flight.len(),
            total,
            away,
            pause: auto.pause,
        }
    }

    /// The user touched the keyboard, mouse or trackpad.
    pub(crate) fn note_input(&mut self, input: Input) {
        let (auto, now) = (&mut self.auto_index, Instant::now());
        auto.last_input = now;
        match input {
            Input::Light => {}
            Input::Heavy => auto.last_heavy = now,
            Input::ButtonDown => auto.button_held = true,
            Input::ButtonUp => auto.button_held = false,
        }
    }

    /// The window lost focus, and with it the release of a held button.
    pub(crate) fn window_unfocused(&mut self) {
        self.auto_index.button_held = false;
    }

    /// The window came to the front, maybe after photos were added outside.
    pub(crate) fn window_focused(&mut self) {
        if self.auto_index.walked_at.elapsed() >= WALK_AGAIN {
            self.auto_index.walked = None;
        }
    }

    /// When to run [`Self::pump_auto_index`] next. Not work in flight, so
    /// the app still counts as idle.
    pub(crate) fn auto_index_wake_at(&self) -> Option<Instant> {
        self.auto_index.wake_at
    }

    /// Whether the index worker still has automatic work, or may soon.
    pub(super) fn auto_index_keeps_model(&self) -> bool {
        !self.auto_index.in_flight.is_empty()
            || self.auto_index.backlog.len > 0
                && self
                    .auto_index
                    .paused_at
                    .is_none_or(|at| at.elapsed() < KEEP_MODEL)
    }

    pub(super) fn auto_index_queued(&self, photo: &Path) -> bool {
        self.auto_index.in_flight.contains(photo)
    }

    pub(super) fn auto_index_in_flight(&self) -> bool {
        !self.auto_index.in_flight.is_empty()
    }

    /// Take what the walks found and give the worker its next photo.
    /// `at_rest` is whether the app has no other work in flight.
    pub(crate) fn pump_auto_index(&mut self, at_rest: bool) {
        self.auto_index.wake_at = None;
        if !self.auto_index.started {
            return;
        }
        if self.search_choice_open() {
            // With no folder yet there is nothing to search.
            if !self.catalog.folders().is_empty() {
                if self.may_ask_unprompted(at_rest) {
                    self.ask_to_turn_search_on();
                }
                self.auto_index.wake_at = Some(Instant::now() + Duration::from_secs(1));
            }
            return;
        }
        let before = self.auto_index_status();
        let model = super::search::model_ready();
        self.follow_catalog(model);
        self.land_walks();
        self.repeat_catalog_search();

        let now = Instant::now();
        let checked = self.auto_index_checks(now);
        let since_input = now.duration_since(self.auto_index.last_input);
        let since_heavy = now.duration_since(self.auto_index.last_heavy);
        let pace = Conditions {
            on: self.auto_index_wanted(),
            ours: checked.ours,
            able: model || LABELS_OFFERED,
            failed: self.auto_index.failed,
            on_battery: checked.on_battery,
            app_at_rest: at_rest && !self.batch_running() && !self.slideshow_playing(),
            since_input,
            since_heavy,
            button_held: self.auto_index.button_held,
        }
        .pace();
        let pause = pace.err();
        self.auto_index.pause = pause;
        self.auto_index.paused_at = match pause {
            Some(_) => self.auto_index.paused_at.or(Some(now)),
            None => None,
        };

        let left = self.auto_index.backlog.len;
        if !model
            && self.auto_index_wanted()
            && self
                .auto_index
                .counts
                .values()
                .any(|(photos, _)| *photos > 0)
            && !self.auto_index.declined
            && self.may_ask_unprompted(at_rest)
        {
            self.ask_for_search_model();
        }
        if let Ok(pace) = pace {
            let open = self.open_dir().map(Path::to_path_buf);
            while self.auto_index.may_submit(pace, now) && self.index_worker_free() {
                let Some(photo) = self.auto_index.backlog.take(open.as_deref()) else {
                    break;
                };
                if self.submit_for_index(photo.clone()) {
                    self.auto_index.in_flight.insert(photo);
                }
            }
        }

        let working = !self.auto_index.in_flight.is_empty()
            || self.auto_index.walk.is_some()
            || self.auto_index.folder_walk.is_some();
        let wait = match pause {
            _ if working => Some(POLL),
            _ if left == 0 => None,
            // Once more, to give the model's memory back.
            Some(Pause::Off | Pause::Failed) => self.index_worker_up().then_some(RECHECK),
            Some(Pause::Working) if since_heavy < STILL => Some(STILL - since_heavy),
            Some(Pause::Working) => Some(Duration::from_secs(1)),
            Some(_) => Some(RECHECK),
            None => Some(POLL),
        };
        self.auto_index.wake_at = wait.map(|d| now + d);
        if self.show_settings && self.auto_index_status() != before {
            self.request_redraw();
        }
    }

    /// Start the walks a new catalog, folder list or open folder calls for.
    fn follow_catalog(&mut self, model: bool) {
        if !self.auto_index_wanted() {
            return;
        }
        let catalog_dir = self.catalog.at().path();
        let roots = self.catalog.folders();
        let same_catalog = match &self.auto_index.walked {
            Some((dir, walked, with))
                if dir == catalog_dir && walked == roots && *with == model =>
            {
                self.follow_open_folder(model);
                return;
            }
            Some((dir, ..)) => dir == catalog_dir,
            None => true,
        };
        let (catalog_dir, roots) = (catalog_dir.to_path_buf(), roots.to_vec());
        let auto = &mut self.auto_index;
        if !same_catalog {
            auto.backlog = Backlog::default();
            auto.counts.clear();
            // A late answer for the last catalog says nothing of this one.
            auto.in_flight.clear();
            auto.lock = None;
            auto.failed = false;
        }
        auto.checked = None;
        let listed = |dir: &Path| roots.iter().any(|r| dir.starts_with(r));
        auto.backlog.retain(listed);
        auto.counts.retain(|dir, _| listed(dir));
        auto.walked_at = Instant::now();
        auto.folder = None;
        auto.walk = if roots.is_empty() {
            None
        } else {
            start(catalog_dir.clone(), Scope::Roots(roots.clone()), model)
                .map(|w| (w, HashSet::new()))
        };
        auto.walked = Some((catalog_dir, roots, model));
        self.follow_open_folder(model);
    }

    fn follow_open_folder(&mut self, model: bool) {
        let open = self.open_dir();
        if open == self.auto_index.folder.as_deref() {
            return;
        }
        let open = open.map(Path::to_path_buf);
        self.auto_index.folder_walk = open
            .clone()
            .filter(|dir| self.catalog.contains(dir))
            .and_then(|dir| {
                start(
                    self.catalog.at().path().to_path_buf(),
                    Scope::Folder(dir),
                    model,
                )
            });
        self.auto_index.folder = open;
    }

    fn land_walks(&mut self) {
        /// Folders taken in one frame.
        const PER_FRAME: usize = 256;
        for _ in 0..PER_FRAME {
            match self.auto_index.folder_walk.as_ref().and_then(Walk::poll) {
                Some(Event::Folder(found)) => self.found(found),
                Some(Event::Done(result)) => {
                    self.auto_index.folder_walk = None;
                    self.walk_ended(result);
                }
                None => break,
            }
        }
        for _ in 0..PER_FRAME {
            let event = self.auto_index.walk.as_ref().and_then(|(w, _)| w.poll());
            match event {
                Some(Event::Folder(found)) => {
                    if let Some((_, seen)) = self.auto_index.walk.as_mut() {
                        seen.insert(found.dir.clone());
                    }
                    self.found(found);
                }
                Some(Event::Done(result)) => {
                    if let (Some((_, seen)), true) = (self.auto_index.walk.take(), result.is_ok()) {
                        // Folders deleted or unplugged since the last walk.
                        self.auto_index.backlog.retain(|dir| seen.contains(dir));
                        self.auto_index.counts.retain(|dir, _| seen.contains(dir));
                    }
                    self.walk_ended(result);
                }
                None => break,
            }
        }
    }

    fn walk_ended(&mut self, result: Result<(), String>) {
        if let Err(e) = result {
            eprintln!("[search] {e}");
            self.auto_index.failed = true;
        }
    }

    fn found(&mut self, found: Found) {
        let auto = &mut self.auto_index;
        auto.counts
            .insert(found.dir.clone(), (found.photos, found.away));
        let todo = found
            .todo
            .into_iter()
            .filter(|p| !auto.in_flight.contains(p))
            .collect();
        auto.backlog.set(&found.dir, todo);
        if found.changed {
            self.apple_photos_month_changed(&found.dir);
        }
    }

    fn auto_index_checks(&mut self, now: Instant) -> Checked {
        if let Some((at, checked)) = self.auto_index.checked {
            if now.duration_since(at) < RECHECK {
                return checked;
            }
        }
        if self.auto_index.lock.is_none() && self.auto_index_wanted() {
            self.auto_index.lock = take_lock(self.catalog.at().path());
        }
        let checked = Checked {
            on_battery: crate::shell::power::on_battery(),
            ours: self.auto_index.lock.is_some(),
        };
        self.auto_index.checked = Some((now, checked));
        checked
    }

    /// Note the worker's answer, if it is for a photo this queued.
    pub(super) fn land_auto_index(&mut self, outcome: &IndexOutcome) {
        if !self.auto_index.in_flight.remove(&outcome.path) {
            return;
        }
        self.auto_index.landed_at = Instant::now();
        let model_error = |e: &IndexError| matches!(e, IndexError::Model(_));
        if outcome.result.errors().any(model_error) {
            self.auto_index.model_errors += 1;
            self.auto_index.failed |= self.auto_index.model_errors >= MAX_MODEL_ERRORS;
        } else {
            self.auto_index.model_errors = 0;
        }
        self.auto_index.search_behind = true;
        self.repeat_catalog_search();
        // A search on screen can now look at the rest of its folder.
        let auto = &self.auto_index;
        let done = auto.folder.as_deref().is_some_and(|dir| {
            outcome.path.starts_with(dir)
                && !auto.backlog.folders.contains_key(dir)
                && !auto.in_flight.iter().any(|p| p.parent() == Some(dir))
        });
        if done && self.search_text_in(SearchScope::Folder).is_some() {
            self.repeat_search();
        }
    }

    /// Search the catalog again for the page on show, once everything found
    /// to index is done.
    fn repeat_catalog_search(&mut self) {
        let auto = &mut self.auto_index;
        let working = auto.backlog.len > 0
            || !auto.in_flight.is_empty()
            || auto.walk.is_some()
            || auto.folder_walk.is_some();
        if working || !std::mem::take(&mut auto.search_behind) {
            return;
        }
        if self.search_text_in(SearchScope::Catalog).is_some() {
            self.repeat_search();
        }
    }
}

fn start(catalog_dir: PathBuf, scope: Scope, model: bool) -> Option<Walk> {
    Walk::start(catalog_dir, scope, model)
        .inspect_err(|e| eprintln!("[search] could not look for photos: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{folder_app, temp_folder};

    fn clear() -> Conditions {
        Conditions {
            on: true,
            ours: true,
            able: true,
            failed: false,
            on_battery: false,
            app_at_rest: true,
            since_input: QUIET,
            since_heavy: QUIET,
            button_held: false,
        }
    }

    #[test]
    fn indexing_runs_only_when_nothing_holds_it() {
        assert_eq!(clear().pace(), Ok(Pace::Full));
        let with = |change: fn(&mut Conditions)| {
            let mut c = clear();
            change(&mut c);
            c.pace().err()
        };
        assert_eq!(with(|c| c.on = false), Some(Pause::Off));
        assert_eq!(with(|c| c.ours = false), Some(Pause::OtherWindow));
        assert_eq!(with(|c| c.able = false), Some(Pause::NoModel));
        assert_eq!(with(|c| c.failed = true), Some(Pause::Failed));
        assert_eq!(with(|c| c.on_battery = true), Some(Pause::Battery));
        assert_eq!(with(|c| c.app_at_rest = false), Some(Pause::Working));
        assert_eq!(with(|c| c.button_held = true), Some(Pause::Working));
        assert_eq!(with(|c| c.since_heavy = STILL / 2), Some(Pause::Working));
    }

    #[test]
    fn indexing_goes_gently_while_the_user_looks_around() {
        let mut c = clear();
        c.since_input = Duration::ZERO;
        assert_eq!(c.pace(), Ok(Pace::Gentle));
        c.since_heavy = STILL;
        assert_eq!(c.pace(), Ok(Pace::Gentle), "a scroll that has ended");

        let mut auto = AutoIndex::default();
        let landed = auto.landed_at;
        assert!(!auto.may_submit(Pace::Gentle, landed + GENTLE_GAP / 2));
        assert!(auto.may_submit(Pace::Gentle, landed + GENTLE_GAP));
        auto.in_flight.insert("a.jpg".into());
        assert!(!auto.may_submit(Pace::Gentle, landed + GENTLE_GAP * 9));
        assert!(auto.may_submit(Pace::Full, landed));
    }

    #[test]
    fn a_held_button_is_let_go_by_its_release_or_the_window() {
        let (mut app, _dir, _) = folder_app("auto-held", 1);
        app.note_input(Input::ButtonDown);
        app.note_input(Input::Light);
        assert!(app.auto_index.button_held);
        app.note_input(Input::ButtonUp);
        assert!(!app.auto_index.button_held);
        app.note_input(Input::ButtonDown);
        app.window_unfocused();
        assert!(!app.auto_index.button_held);
    }

    #[test]
    fn the_open_folder_goes_first_and_the_rest_in_order() {
        let p = |s: &str| PathBuf::from(s);
        let mut backlog = Backlog::default();
        backlog.set(&p("/a"), [p("/a/1"), p("/a/2")].into());
        backlog.set(&p("/b"), [p("/b/1")].into());
        backlog.set(&p("/c"), [p("/c/1")].into());
        // Found again with less left: replaced, not added to.
        backlog.set(&p("/a"), [p("/a/2")].into());
        assert_eq!(backlog.len, 3);
        let order: Vec<_> = std::iter::from_fn(|| backlog.take(Some(&p("/c")))).collect();
        assert_eq!(order, [p("/c/1"), p("/a/2"), p("/b/1")]);
        assert_eq!(backlog.len, 0);
    }

    #[test]
    fn a_catalog_search_runs_again_once_everything_is_indexed() {
        let mut two = crate::app::results::tests::Two::new("auto-results");
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        two.search(&[&a]);
        let app = &mut two.app;
        app.auto_index.in_flight = [a.clone(), b.clone()].into();
        let landed = |path: &PathBuf| IndexOutcome {
            path: path.clone(),
            result: Default::default(),
        };
        app.land_auto_index(&landed(&a));
        assert!(!app.searching(), "one is still out");
        app.land_auto_index(&landed(&b));
        assert!(app.searching(), "looks again for the page");
    }

    #[test]
    fn one_window_at_a_time_indexes_a_catalog() {
        let dir = temp_folder("auto-lock");
        let held = take_lock(&dir);
        assert!(held.is_some());
        assert!(take_lock(&dir).is_none());
        drop(held);
        assert!(take_lock(&dir).is_some());
    }

    /// Catches indexing counted as a batch, which would keep one undo step
    /// open for as long as it ran.
    // The App Store build has no search to turn on.
    #[cfg(not(feature = "app-store"))]
    #[test]
    fn indexing_is_not_a_batch_and_finds_the_catalogs_folders() {
        let (mut app, dir, _) = folder_app("auto-walk", 3);
        let catalog = temp_folder("auto-walk-catalog");
        app.catalog = crate::persist::catalog::Catalog::create_at(
            crate::persist::catalog::CatalogRef::in_dir(&catalog, "test").unwrap(),
            vec![dir.clone()],
        )
        .unwrap();
        app.pump_auto_index(true);
        assert_eq!(app.auto_index_status().total, 0, "not started, so no walk");
        app.auto_index.started = true;
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.auto_index_status().total == 0 || app.auto_index.walk.is_some() {
            assert!(Instant::now() < deadline, "the walk never landed");
            app.pump_auto_index(false);
            std::thread::sleep(Duration::from_millis(2));
        }
        let status = app.auto_index_status();
        // Off macOS a photo lacks nothing until the model is here.
        let lacking = LABELS_OFFERED || crate::app::search::model_ready();
        assert_eq!(
            (status.total, status.left),
            (3, if lacking { 3 } else { 0 })
        );
        app.auto_index.in_flight.insert(dir.join("0.jpg"));
        assert!(!app.batch_running());
        app.catalog.remove_folder(&dir);
        app.pump_auto_index(false);
        assert_eq!(
            app.auto_index_status().total,
            0,
            "a removed folder is dropped"
        );
    }

    #[test]
    fn a_no_to_the_download_is_remembered_whoever_asked() {
        let (mut app, _dir, _) = folder_app("auto-declined", 1);
        app.search_model_question_for_test();
        app.answer_search_question(false);
        assert!(app.auto_index.declined);
        app.set_auto_index(true);
        assert!(!app.auto_index.declined, "turning it on asks again");
    }

    // The App Store build has no search to turn on.
    #[cfg(not(feature = "app-store"))]
    #[test]
    fn search_is_asked_about_before_its_model_and_a_no_ends_it() {
        use crate::app::search::SearchQuestion;
        let (mut app, dir, _) = folder_app("auto-ask", 1);
        app.catalog.add_folder(&dir);
        app.auto_index.started = true;
        app.forget_search_choice_for_test();
        assert!(!app.search_on());
        app.pump_auto_index(true);
        assert_eq!(app.search_question(), None, "not while the user is busy");
        app.auto_index.last_input = Instant::now() - QUIET;
        app.pump_auto_index(true);
        assert_eq!(app.search_question(), Some(SearchQuestion::TurnOn));
        assert!(app.auto_index.walked.is_none(), "nothing looked at yet");
        // A key meant for the photos neither answers nor rates behind it.
        assert_eq!(
            app.input_blocker(),
            Some(crate::command::Blocker::SearchQuestion)
        );
        app.answer_search_question(false);
        app.pump_auto_index(true);
        assert_eq!(app.search_question(), None);
        assert!(!app.search_on());
        assert_eq!(app.auto_index_status().pause, Some(Pause::Off));
    }
}
