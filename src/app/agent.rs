//! What an agent may do (control channel, MCP, WebMCP). It drives the app
//! through the same [`Command`]s as the keyboard, but it reads photo names
//! that anyone can write, so it can be talked into things. Every command it
//! sends passes [`App::run_from_agent`], which holds it to the [`Anchor`]:
//! the folder the user has open. Every folder change that is not an agent's
//! command moves the anchor (the picker, the command line, Finder, the tree
//! and the keyboard, a catalog). A launch restore puts back the anchor saved
//! with the session, or, for a session saved without one, anchors the
//! folder it reopens. An agent's command never moves it. So an agent works
//! in the user's folder and, unless the user opened a single photo, the
//! folders inside it; it can go back up to the anchor, and never above it.
//! A photo that links out of the anchor is out of reach too. Catalogs and
//! preset folders are the user's alone.

use std::path::{Path, PathBuf};

use super::{App, StatusKind};
#[cfg(not(target_arch = "wasm32"))]
use crate::command::Photos;
use crate::command::{Command, CommandError, ExportParams, Outcome};
use crate::export::metadata::Keep;
use crate::export::{ExportSettings, ExportTarget, FolderChoice};

pub(super) const EXPORT_REFUSED: &str = "an agent can export only into the folder the user \
                                         has open, a folder inside it, or the export form's \
                                         own folder";

const USER_ONLY: &str = "an agent can't make, open or switch catalogs, save presets, add \
                         preset folders or import GPS tracks; the user does that in the app";

const NO_SEARCH: &str = "search runs only in the desktop app downloaded from lightphotos.app, \
                         which can download its model";

const SEARCH_OFF: &str = "search is off; the user can turn it on in Settings";

const NO_SCORING: &str = "scoring runs only in the macOS app, which has Apple's Vision \
                          framework";

#[cfg(target_arch = "wasm32")]
const BROWSER_PICKS: &str = "the browser opens folders only through its folder picker; ask the \
                             user to pick one";

#[cfg(target_arch = "wasm32")]
const BROWSER_NOTES: &str = "You are in the browser app: commands act on what it shows and \
                             selects. Only the user picks the folder, through the browser's \
                             picker; with none picked, ask the user to pick one. export writes \
                             only into the picked folder's Exports folder, or to Immich when the \
                             export form uploads there.";

/// The folder the user has open, resolved once when it is set.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Anchor {
    path: PathBuf,
    /// False when the user opened one photo: then only its folder (and that
    /// folder's `Exports`) is in reach, not the folders inside it.
    recursive: bool,
}

impl Anchor {
    /// `dir` as an anchor, or `None` when it does not resolve.
    pub(super) fn new(dir: &Path, recursive: bool) -> Option<Anchor> {
        Some(Anchor {
            path: resolve(dir)?,
            recursive,
        })
    }

    /// The saved anchor again, if it still resolves to the same folder.
    #[cfg(not(target_arch = "wasm32"))]
    fn revalidated(&self) -> Option<Anchor> {
        Anchor::new(&self.path, self.recursive).filter(|again| again == self)
    }

    /// Whether `real`, a resolved folder, is in reach.
    fn covers(&self, real: &Path) -> bool {
        match self.recursive {
            true => real.starts_with(&self.path),
            false => {
                real == self.path || real.starts_with(self.path.join(crate::export::EXPORTS_DIR))
            }
        }
    }

    /// Whether the folder `dir` is in reach, once resolved.
    pub(super) fn holds(&self, dir: &Path) -> bool {
        resolve(dir).is_some_and(|real| self.covers(&real))
    }

    /// Whether the photo `file` is in reach: the folder it really lives in,
    /// after its own link resolves, is.
    #[cfg(not(target_arch = "wasm32"))]
    fn holds_photo(&self, file: &Path) -> bool {
        std::fs::canonicalize(file)
            .ok()
            .and_then(|real| real.parent().map(|dir| self.covers(dir)))
            .unwrap_or(false)
    }
}

/// Where an agent's export may land: inside the anchor, or inside the
/// export form's own folder (resolved).
// The browser exports only into the picked folder; nothing reads this there.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "the browser exports only into the picked folder")
)]
pub(super) struct ExportConfine {
    anchor: Option<Anchor>,
    form_folder: Option<PathBuf>,
}

impl ExportConfine {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn holds(&self, dir: &Path) -> bool {
        resolve(dir).is_some_and(|real| {
            self.anchor.as_ref().is_some_and(|a| a.covers(&real))
                || self
                    .form_folder
                    .as_ref()
                    .is_some_and(|f| real.starts_with(f))
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve(path: &Path) -> Option<PathBuf> {
    crate::paths::resolve(path)
}

/// The browser names no folder by path: it reaches only the picked one.
#[cfg(target_arch = "wasm32")]
fn resolve(_path: &Path) -> Option<PathBuf> {
    None
}

/// A path the user gave, made absolute. With no `..` it keeps its spelling,
/// so a photo that is a link opens in its own folder and Windows gets no
/// `\\?\` path. With a `..` the folder part resolves, as the OS reads it
/// (`link/..` is the link target's parent), and the name stays.
#[cfg(not(target_arch = "wasm32"))]
fn user_path(path: PathBuf) -> PathBuf {
    if !path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return std::path::absolute(&path).unwrap_or(path);
    }
    let resolved = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent).map(|dir| dir.join(name)),
        _ => std::fs::canonicalize(&path),
    };
    resolved.map(plain).unwrap_or_else(|_| absolute(path))
}

/// `path` without Windows' `\\?\` verbatim prefix where a plain path says
/// the same, as `canonicalize` adds it there.
#[cfg(windows)]
fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn plain(path: PathBuf) -> PathBuf {
    path
}

/// `path` made absolute against the working directory, with `.` and `..`
/// taken out by name. `lightphotos ../shoot` must name that folder, not
/// whatever a later launch's working directory makes of it.
#[cfg(not(target_arch = "wasm32"))]
fn absolute(path: PathBuf) -> PathBuf {
    let Ok(full) = std::path::absolute(&path) else {
        return path;
    };
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

impl App {
    /// Opens a path from the command line or Finder, made absolute
    /// ([`user_path`]).
    pub(crate) fn open_from_user(&mut self, path: PathBuf) {
        #[cfg(not(target_arch = "wasm32"))]
        let path = user_path(path);
        self.open(path);
    }

    /// Makes `dir` the anchor: what the user now has open.
    pub(super) fn set_anchor(&mut self, dir: &Path, recursive: bool) {
        self.folder_anchor = Anchor::new(dir, recursive);
    }

    /// After an agent's command: the anchor from before it, if the folder
    /// showing is still inside it; nothing, if the command closed the
    /// folder or left one the anchor doesn't hold.
    pub(super) fn keep_anchor(&mut self, before: Option<Anchor>) {
        self.folder_anchor = before.filter(|anchor| {
            self.folder_sel
                .as_deref()
                .is_some_and(|dir| anchor.holds(dir))
        });
    }

    /// The anchor saved with `session`, for its restore: still the same
    /// folder, holding the restored one, and inside the catalog folder
    /// `root` the session reopened. Nothing otherwise, so a restore never
    /// hands an agent more than the user had open.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn restored_anchor(&self, saved: &Anchor, root: &Path) -> Option<Anchor> {
        let anchor = saved.revalidated()?;
        let root = resolve(root)?;
        let shown = self.folder_sel.as_deref()?;
        (anchor.path.starts_with(&root) && anchor.holds(shown)).then_some(anchor)
    }

    /// Why an agent may not act on the photos `cmd` names: one of them is
    /// outside the anchor, or links out of it. The folder is checked once;
    /// only the entries its listing marked as links resolve one by one.
    #[cfg(not(target_arch = "wasm32"))]
    fn photos_outside_anchor(&self, cmd: &Command) -> Option<String> {
        let paths = self.resolve(cmd.photos()?).ok()?;
        let playlist = self.playlist.as_ref()?;
        let anchor = self.folder_anchor.as_ref();
        let folder_held = anchor
            .zip(playlist.dir())
            .is_some_and(|(a, dir)| a.holds(dir));
        let outside = paths
            .iter()
            .find(|photo| match playlist.links().contains(*photo) {
                true => !anchor.is_some_and(|a| a.holds_photo(photo)),
                false => !folder_held,
            })?;
        Some(format!(
            "an agent can act only on photos inside the folder the user has open; {} is \
             outside it, or links outside",
            outside.display()
        ))
    }

    /// The first photo the open folder lists that links out of the anchor.
    #[cfg(not(target_arch = "wasm32"))]
    fn link_outside(&self) -> Option<PathBuf> {
        let playlist = self.playlist.as_ref()?;
        let anchor = self.folder_anchor.as_ref();
        playlist
            .links()
            .iter()
            .find(|photo| !anchor.is_some_and(|a| a.holds_photo(photo)))
            .cloned()
    }

    #[cfg(target_arch = "wasm32")]
    fn link_outside(&self) -> Option<PathBuf> {
        None
    }

    /// A photo's file is a handle in the browser, never a link.
    #[cfg(target_arch = "wasm32")]
    fn photos_outside_anchor(&self, _cmd: &Command) -> Option<String> {
        None
    }

    /// Why a screenshot would show an agent what it may not see: there is
    /// no anchor, the open folder is outside it, or the folder lists a
    /// photo that links out of it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn screenshot_shows_outside(&self) -> Option<String> {
        let open_and_unheld = self.folder_sel.is_some() && !self.folder_held();
        if self.folder_anchor.is_none() || open_and_unheld || self.on_results() {
            return Some("no screenshot for an agent: the user has no folder open for it".into());
        }
        let outside = self.link_outside()?;
        Some(format!(
            "no screenshot for an agent: {} links outside the folder the user has open",
            outside.display()
        ))
    }

    /// Whether the open folder is the anchor or inside it. A catalog
    /// search's photos come from anywhere, so on its page nothing is held.
    #[cfg(not(target_arch = "wasm32"))]
    fn folder_held(&self) -> bool {
        if self.on_results() {
            return false;
        }
        let anchor = self.folder_anchor.as_ref();
        self.folder_sel
            .as_deref()
            .is_some_and(|dir| anchor.is_some_and(|a| a.holds(dir)))
    }

    /// Whether `photo`, one the open folder lists, is in reach: it is no
    /// link, or links inside the anchor.
    #[cfg(not(target_arch = "wasm32"))]
    fn photo_held(&self, photo: &Path) -> bool {
        let link = self
            .playlist
            .as_ref()
            .is_some_and(|pl| pl.links().contains(photo));
        !link
            || self
                .folder_anchor
                .as_ref()
                .is_some_and(|a| a.holds_photo(photo))
    }

    /// The `state` an agent gets.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn agent_state(&self) -> super::State {
        let roots = match &self.folder_anchor {
            Some(anchor) => self
                .folder_roots()
                .iter()
                .filter(|root| anchor.holds(root))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        let photo_held = self
            .selected_path()
            .is_none_or(|photo| self.photo_held(&photo));
        super::State::of(self).for_agent(roots, self.folder_held(), photo_held)
    }

    /// The `list` an agent gets.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn agent_list(&self) -> super::PhotoList {
        super::PhotoList::for_agent(self, self.folder_held(), |photo| !self.photo_held(photo))
    }

    /// The `commands` listing an agent gets: the shown photo's develop
    /// values only when that photo is in reach.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn agent_listing(&self) -> crate::command::Listing {
        let shown_held =
            self.folder_held() && self.shown.path().is_none_or(|photo| self.photo_held(photo));
        let listing = match shown_held {
            true => self.listing(),
            false => crate::command::listing(None),
        };
        self.agent_commands(listing)
    }

    /// In the browser no path policy applies; an agent sees what the app does.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn agent_state(&self) -> super::State {
        super::State::of(self)
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn agent_list(&self) -> super::PhotoList {
        super::PhotoList::for_agent(self, true, |_| false)
    }

    /// With the notes the native server gives in its MCP `initialize`,
    /// which WebMCP has no place for.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn agent_listing(&self) -> crate::command::Listing {
        let mut listing = self.agent_commands(self.listing());
        listing.notes = Some(format!("{} {BROWSER_NOTES}", crate::command::AGENT_NOTES));
        listing
    }

    /// Why nothing can be searched or indexed, if so.
    pub(super) fn no_search_reason(&self) -> Option<&'static str> {
        if !crate::app::SEARCH_OFFERED {
            return Some(NO_SEARCH);
        }
        (!self.search_on()).then_some(SEARCH_OFF)
    }

    /// Why an agent can never run `cmd` here, whatever it names. The
    /// listing an agent gets leaves these commands out.
    fn agent_refusal(&self, cmd: &Command) -> Option<&'static str> {
        match cmd {
            Command::NewCatalog(_)
            | Command::OpenCatalog(_)
            | Command::SwitchCatalog(_)
            | Command::AddPresetFolder(_)
            | Command::ImportGpsTracks(_)
            | Command::SavePreset(_) => Some(USER_ONLY),
            #[cfg(target_arch = "wasm32")]
            Command::OpenFolder(_) => Some(BROWSER_PICKS),
            Command::Score(_) if !self.scoring_available() => Some(NO_SCORING),
            Command::Index(_) => self.no_search_reason(),
            _ => None,
        }
    }

    /// `listing` less the commands `agent_refusal` refuses.
    fn agent_commands(&self, mut listing: crate::command::Listing) -> crate::command::Listing {
        let refused: Vec<&str> = Command::examples()
            .iter()
            .filter(|cmd| self.agent_refusal(cmd).is_some())
            .map(Command::id)
            .collect();
        listing.commands.retain(|info| !refused.contains(&info.id));
        listing
    }

    /// Runs a command an agent sent, once it passes the checks here. The
    /// anchor is put back after, so nothing the command opened moves it.
    pub(crate) fn run_from_agent(&mut self, cmd: Command) -> Result<Outcome, CommandError> {
        let refuse = |reason: &str| CommandError::Failed {
            reason: reason.into(),
        };
        if let Some(why) = self.agent_refusal(&cmd) {
            return Err(refuse(why));
        }
        // A search's photos come from every folder of the catalog.
        if self.on_results() && !matches!(cmd, Command::OpenFolder(_)) {
            return Err(refuse(
                "the user is looking at a search of the whole catalog, which an agent can't \
                 see; open their folder first",
            ));
        }
        match &cmd {
            Command::Export(p) => return self.agent_export(p.clone()),
            // `agent_refusal` refused these above.
            Command::NewCatalog(_)
            | Command::OpenCatalog(_)
            | Command::SwitchCatalog(_)
            | Command::AddPresetFolder(_)
            | Command::ImportGpsTracks(_)
            | Command::SavePreset(_) => {}
            Command::OpenFolder(p) => {
                let real = resolve(&p.path).filter(|real| {
                    self.folder_anchor
                        .as_ref()
                        .is_some_and(|anchor| anchor.covers(real))
                });
                let Some(real) = real else {
                    return Err(refuse(
                        "an agent can open only the folder the user has open, or a folder \
                         inside it",
                    ));
                };
                // Open what was checked, so a link swapped in later can't
                // move where the sidecars go.
                // Spelled under the catalog folder it lies in, so the tree
                // and the catalog see a folder they already list.
                let path = self
                    .catalog
                    .folders()
                    .iter()
                    .find_map(|root| {
                        let tail = real.strip_prefix(resolve(root)?).ok()?;
                        Some(match tail.as_os_str().is_empty() {
                            true => root.clone(),
                            false => root.join(tail),
                        })
                    })
                    .unwrap_or(real);
                let before = self.folder_anchor.clone();
                let out = self.run(Command::OpenFolder(crate::command::OpenFolderParams {
                    path,
                }));
                self.keep_anchor(before);
                return out;
            }
            // These put a photo on screen, where `commands` and a screenshot
            // read it: not while the folder lists one that links outside.
            Command::View(_) | Command::Select(_) | Command::Navigate(_) => {
                if let Some(photo) = self.link_outside() {
                    return Err(refuse(&format!(
                        "an agent can't move through this folder: {} links outside the \
                         folder the user has open",
                        photo.display()
                    )));
                }
            }
            // These act on the open folder's photos, or on nothing on disk.
            Command::Zoom(_)
            | Command::Filter(_)
            | Command::Sort(_)
            | Command::Rate(_)
            | Command::Flag(_)
            | Command::Label(_)
            | Command::Rotate(_)
            | Command::Score(_)
            | Command::Index(_)
            | Command::Develop(_)
            | Command::Reset(_)
            | Command::AutoTone(_)
            | Command::Monochrome(_)
            | Command::Crop(_)
            | Command::AddMask(_)
            | Command::SetMask(_)
            | Command::ClearMasks(_)
            | Command::CopySettings(_)
            | Command::PasteSettings(_)
            | Command::Preset(_)
            | Command::ClearGeotags
            | Command::Undo
            | Command::Redo => {}
        }
        if let Some(why) = self.photos_outside_anchor(&cmd) {
            return Err(refuse(&why));
        }
        let before = self.folder_anchor.clone();
        let out = self.run(cmd);
        self.keep_anchor(before);
        out
    }

    /// What an agent's export would do, held to the anchor and the form's
    /// folder: the photos and the settings, or why it may not run.
    fn plan_agent_export(
        &mut self,
        p: ExportParams,
    ) -> Result<(Vec<PathBuf>, ExportSettings, ExportConfine), CommandError> {
        let refuse = |reason: String| CommandError::Failed { reason };
        let cmd = Command::Export(p.clone());
        self.check(&cmd)?;
        if let Some(why) = self.photos_outside_anchor(&cmd) {
            return Err(refuse(why));
        }
        let form_folder: Option<PathBuf> = match &self.export_settings().target {
            #[cfg(not(target_arch = "wasm32"))]
            ExportTarget::Folder(FolderChoice::Custom(dir)) => resolve(dir),
            _ => None,
        };
        let confine = ExportConfine {
            anchor: self.folder_anchor.clone(),
            form_folder,
        };
        let Ok(settings) = confine_agent_export(
            p.settings,
            self.export_settings(),
            self.folder_sel.as_deref(),
            &confine,
        ) else {
            return Err(refuse(self.refuse_agent_export()));
        };
        Ok((self.resolve(&p.photos)?, settings, confine))
    }

    fn agent_export(&mut self, p: ExportParams) -> Result<Outcome, CommandError> {
        let refuse = |reason: String| CommandError::Failed { reason };
        let (paths, settings, confine) = self.plan_agent_export(p)?;
        let pending = self
            .export_with(paths.clone(), Some(settings), Some(&confine))
            .map_err(refuse)?;
        self.request_redraw();
        Ok(Outcome {
            photos: paths.len(),
            pending,
        })
    }

    /// Runs a command the Assistant's agent sent, or holds it until the user
    /// allows it in the panel when no undo would take it back.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn run_from_assistant(
        &mut self,
        cmd: Command,
    ) -> Result<serde_json::Value, CommandError> {
        if undoes(&cmd) {
            let out = self.run_from_agent(cmd)?;
            return Ok(serde_json::to_value(out).unwrap_or_default());
        }
        if let Some(why) = self.agent_refusal(&cmd) {
            return Err(CommandError::Failed { reason: why.into() });
        }
        if self.assistant.asking().is_some() {
            return Err(CommandError::Failed {
                reason: "the user has not answered the last request yet; end your turn and \
                         wait for them"
                    .into(),
            });
        }
        let held = self.hold(cmd)?;
        self.assistant.ask(held);
        Ok(serde_json::json!({
            "waiting_for_user": true,
            "note": "Nothing has run. The app is asking the user to allow it. End your turn; \
                     do not send it again.",
        }))
    }

    /// `cmd` with everything it would read from the app at run time settled
    /// now, so what runs is what the user was shown.
    #[cfg(not(target_arch = "wasm32"))]
    fn hold(&mut self, cmd: Command) -> Result<Held, CommandError> {
        self.check(&cmd)?;
        let folder = self.folder_sel.clone().ok_or(CommandError::NoPhotos)?;
        let (cmd, what) = match cmd {
            Command::Export(p) => {
                let (photos, settings, _) = self.plan_agent_export(p)?;
                let what = HeldWhat::Export {
                    photos: photos.len(),
                    to: match &settings.target {
                        ExportTarget::Immich => None,
                        ExportTarget::Folder(FolderChoice::ExportsSubfolder) => {
                            Some(folder.join(crate::export::EXPORTS_DIR))
                        }
                        ExportTarget::Folder(FolderChoice::Custom(dir)) => Some(dir.clone()),
                    },
                };
                let pinned = ExportParams {
                    photos: Photos::Named(photos),
                    settings: Some(settings),
                };
                (Command::Export(pinned), what)
            }
            other => (other, HeldWhat::ClearLocations),
        };
        Ok(Held { cmd, folder, what })
    }

    /// Runs a held command the user allowed. Refused once another folder is
    /// open: some commands act on the open folder, and the user was shown
    /// this one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn run_held(&mut self, held: Held) -> Result<Outcome, CommandError> {
        if self.folder_sel.as_ref() != Some(&held.folder) {
            return Err(CommandError::Failed {
                reason: crate::i18n::t().assistant_folder_changed.into(),
            });
        }
        self.run_from_agent(held.cmd)
    }

    /// Says an agent's export was refused, to the user too, and returns why.
    pub(super) fn refuse_agent_export(&mut self) -> String {
        self.set_status(StatusKind::Error, EXPORT_REFUSED.into());
        self.request_redraw();
        EXPORT_REFUSED.into()
    }
}

/// A command waiting for the user's yes.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct Held {
    cmd: Command,
    folder: PathBuf,
    pub(crate) what: HeldWhat,
}

/// What the user is asked to allow.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
pub(crate) enum HeldWhat {
    /// `to` is `None` for an Immich upload.
    Export {
        photos: usize,
        to: Option<PathBuf>,
    },
    ClearLocations,
}

/// Whether the user can take `cmd` back: with Undo, or because it only
/// changes what the app shows. Every command is named, so a new one gets a
/// decision here.
#[cfg(not(target_arch = "wasm32"))]
fn undoes(cmd: &Command) -> bool {
    match cmd {
        Command::Export(_) | Command::ClearGeotags | Command::ImportGpsTracks(_) => false,
        Command::OpenFolder(_)
        | Command::NewCatalog(_)
        | Command::OpenCatalog(_)
        | Command::SwitchCatalog(_)
        | Command::AddPresetFolder(_)
        | Command::SavePreset(_)
        | Command::View(_)
        | Command::Zoom(_)
        | Command::Filter(_)
        | Command::Sort(_)
        | Command::Select(_)
        | Command::Navigate(_)
        | Command::Rate(_)
        | Command::Flag(_)
        | Command::Label(_)
        | Command::Rotate(_)
        | Command::Score(_)
        | Command::Index(_)
        | Command::Develop(_)
        | Command::Reset(_)
        | Command::AutoTone(_)
        | Command::Monochrome(_)
        | Command::Crop(_)
        | Command::AddMask(_)
        | Command::SetMask(_)
        | Command::ClearMasks(_)
        | Command::CopySettings(_)
        | Command::PasteSettings(_)
        | Command::Preset(_)
        | Command::Undo
        | Command::Redo => true,
    }
}

/// The settings an agent's `export` runs with, or why it may not run. An
/// agent picks the size, format, sharpening and naming. The rest is the
/// form's: the album, the copyright, and whether location and identity data
/// stay in (only when the form keeps them too). The destination must be
/// inside `confine`, or Immich when the form uploads there.
pub(super) fn confine_agent_export(
    given: Option<ExportSettings>,
    form: &ExportSettings,
    open_folder: Option<&Path>,
    confine: &ExportConfine,
) -> Result<ExportSettings, String> {
    let mut settings = given.unwrap_or_else(|| form.clone());
    settings.keep = Keep {
        location: settings.keep.location && form.keep.location,
        identity: settings.keep.identity && form.keep.identity,
    };
    settings.album = form.album.clone();
    settings.copyright = form.copyright.clone();
    let allowed = match &settings.target {
        ExportTarget::Immich => form.target == ExportTarget::Immich,
        // The browser writes only into the picked folder's own Exports.
        #[cfg(target_arch = "wasm32")]
        ExportTarget::Folder(FolderChoice::ExportsSubfolder) => {
            let _ = (open_folder, confine);
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        ExportTarget::Folder(FolderChoice::ExportsSubfolder) => {
            open_folder.is_some_and(|dir| confine.holds(&dir.join(crate::export::EXPORTS_DIR)))
        }
        #[cfg(not(target_arch = "wasm32"))]
        ExportTarget::Folder(FolderChoice::Custom(dir)) => confine.holds(dir),
    };
    if !allowed {
        return Err(EXPORT_REFUSED.into());
    }
    Ok(settings)
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use crate::app::test_support::temp_folder;
    use crate::export::AlbumChoice;

    /// Exports held to `anchor` alone.
    fn confine_to(anchor: &Path) -> ExportConfine {
        ExportConfine {
            anchor: Anchor::new(anchor, true),
            form_folder: None,
        }
    }

    fn nowhere() -> ExportConfine {
        ExportConfine {
            anchor: None,
            form_folder: None,
        }
    }

    fn to(target: ExportTarget) -> ExportSettings {
        ExportSettings {
            target,
            ..ExportSettings::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_path_is_made_absolute_by_name() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(absolute(PathBuf::from(".")), cwd);
        assert_eq!(
            absolute(PathBuf::from("../x/./y/..")),
            cwd.parent().unwrap().join("x")
        );
        assert_eq!(absolute(PathBuf::from("/a/b/../c")), PathBuf::from("/a/c"));
    }

    #[test]
    fn the_agents_listing_leaves_out_what_it_refuses() {
        let mut app = App::new(None);
        let listed: Vec<&str> = app.agent_listing().commands.iter().map(|c| c.id).collect();
        for id in [
            "catalog.new",
            "catalog.open",
            "catalog.switch",
            "preset.save",
            "preset.add_folder",
        ] {
            assert!(!listed.contains(&id), "{id} listed: {listed:?}");
        }
        assert!(listed.contains(&"photo.rate"), "{listed:?}");
        assert_eq!(listed.contains(&"photo.score"), app.scoring_available());
        assert_eq!(listed.contains(&"photo.index"), crate::app::SEARCH_OFFERED);
        for cmd in Command::examples() {
            if listed.contains(&cmd.id()) {
                continue;
            }
            let id = cmd.id();
            let Err(CommandError::Failed { reason }) = app.run_from_agent(cmd) else {
                panic!("{id} is left out of the listing but runs");
            };
            assert!(
                [USER_ONLY, NO_SCORING, NO_SEARCH].contains(&reason.as_str()),
                "{id}: {reason}"
            );
        }
    }

    #[test]
    fn an_agent_exports_only_where_the_user_would() {
        let folder = temp_folder("agent-export");
        let confine = confine_to(&folder);
        let form = ExportSettings::default();
        let check = |given| confine_agent_export(Some(given), &form, Some(&folder), &confine);
        let custom = |dir: PathBuf| to(ExportTarget::Folder(FolderChoice::Custom(dir)));

        assert!(check(to(ExportTarget::default())).is_ok());
        assert!(check(custom(folder.join("Exports/web"))).is_ok());
        assert!(check(custom(std::env::temp_dir())).is_err());
        assert!(check(custom(folder.join("../elsewhere"))).is_err());
        assert!(check(to(ExportTarget::Immich)).is_err());
        assert!(
            confine_agent_export(None, &form, None, &confine).is_err(),
            "no open folder, no Exports folder in it"
        );
        let other = temp_folder("agent-export-other");
        assert!(
            confine_agent_export(None, &form, Some(&other), &confine).is_err(),
            "the form's Exports, but in a folder outside the anchor"
        );
        let immich = to(ExportTarget::Immich);
        assert!(confine_agent_export(None, &immich, None, &nowhere()).is_ok());
        let _ = std::fs::remove_dir_all(&folder);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[cfg(unix)]
    #[test]
    fn an_export_folder_through_a_link_out_is_refused_before_it_is_made() {
        let root = temp_folder("agent-premake");
        let outside = temp_folder("agent-premake-out");
        let photo = root.join("a.jpg");
        std::fs::write(&photo, []).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let mut app = App::new(None);
        app.start_exporter();
        let settings = to(ExportTarget::Folder(FolderChoice::Custom(
            root.join("link/new"),
        )));
        let confine = confine_to(&root);
        let started = app.export_with(vec![photo], Some(settings), Some(&confine));
        assert!(started.is_err(), "{started:?}");
        assert!(!outside.join("new").exists(), "made outside the anchor");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_made_fails_the_agents_export() {
        let root = temp_folder("agent-nomake");
        let photo = root.join("a.jpg");
        std::fs::write(&photo, []).unwrap();
        std::fs::write(root.join("blocker"), []).unwrap();
        let mut app = App::new(None);
        app.start_exporter();
        let settings = to(ExportTarget::Folder(FolderChoice::Custom(
            root.join("blocker/new"),
        )));
        let confine = confine_to(&root);
        let started = app.export_with(vec![photo], Some(settings), Some(&confine));
        assert!(started.is_err(), "{started:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_one_photo_anchor_reaches_its_folder_and_its_exports_only() {
        let dir = temp_folder("agent-anchor-flat");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let flat = Anchor::new(&dir, false).unwrap();
        assert!(flat.holds(&dir));
        assert!(flat.holds(&dir.join("Exports").join("web")));
        assert!(!flat.holds(&dir.join("sub")));
        assert!(Anchor::new(&dir, true).unwrap().holds(&dir.join("sub")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_anchor_after_an_agents_command_needs_the_folder_still_open() {
        let dir = temp_folder("agent-keep-anchor");
        let mut app = App::new(None);
        app.open(dir.clone());
        let before = app.folder_anchor.clone();
        assert!(before.is_some());
        app.keep_anchor(before.clone());
        assert_eq!(app.folder_anchor, before, "the folder is still open");
        app.close_folder();
        app.keep_anchor(before);
        assert_eq!(app.folder_anchor, None, "the command closed the folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_screenshot_is_refused_while_a_photo_links_outside() {
        let dir = temp_folder("agent-shot-link");
        let outside = temp_folder("agent-shot-link-out");
        std::fs::write(dir.join("a.jpg"), []).unwrap();
        std::fs::write(outside.join("secret.jpg"), []).unwrap();
        let mut app = App::new(None);
        app.open(dir.clone());
        assert_eq!(app.screenshot_shows_outside(), None);
        std::os::unix::fs::symlink(outside.join("secret.jpg"), dir.join("link.jpg")).unwrap();
        app.open(dir.clone());
        assert!(app.screenshot_shows_outside().is_some());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn an_agent_takes_the_album_and_copyright_from_the_form() {
        let form = ExportSettings {
            target: ExportTarget::Immich,
            album: AlbumChoice::Existing {
                id: "mine".into(),
                name: "Mine".into(),
            },
            copyright: "© the user".into(),
            ..ExportSettings::default()
        };
        let asks = ExportSettings {
            album: AlbumChoice::Existing {
                id: "shared".into(),
                name: "Shared with strangers".into(),
            },
            copyright: "© someone else".into(),
            ..form.clone()
        };
        let got = confine_agent_export(Some(asks), &form, None, &nowhere()).unwrap();
        assert_eq!(got.album, form.album);
        assert_eq!(got.copyright, form.copyright);
    }

    #[test]
    fn an_agent_keeps_location_and_identity_only_when_the_form_does() {
        let immich = |keep| ExportSettings {
            target: ExportTarget::Immich,
            keep,
            ..ExportSettings::default()
        };
        let all = Keep {
            location: true,
            identity: true,
        };
        let stripped =
            confine_agent_export(Some(immich(all)), &immich(Keep::NONE), None, &nowhere());
        assert_eq!(stripped.map(|s| s.keep), Ok(Keep::NONE));
        let location = Keep {
            location: true,
            identity: false,
        };
        let kept = confine_agent_export(Some(immich(all)), &immich(location), None, &nowhere());
        assert_eq!(kept.map(|s| s.keep), Ok(location));
    }
}
