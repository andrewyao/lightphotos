// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `App`: all viewer state, plus the logic that ties together the GPU
//! renderer, the background loader, the folder store, the egui chrome, and the
//! keyboard bindings. `main.rs` runs the winit event loop and calls into the
//! `pub(crate)` methods and fields here.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::SystemTime;
// std::time::Instant panics on wasm32, which has no OS clock.
use web_time::Instant;

use winit::keyboard::{KeyCode, ModifiersState};
use winit::window::Window;

use crate::decode::image_decode;
use crate::develop::{Adjustments, Crop, Mask, TouchUp, MIN_CROP};
use crate::export::Exporter;
use crate::jobs::loader::Loader;
use crate::navigation::{Cmp, FlagSet, Playlist};
use crate::persist::folder_store::FolderStore;
use crate::renderer::{EguiPaint, GpuError, Renderer};
use crate::ui;

/// The closest manual zoom, in screen pixels per source pixel. The farthest
/// is the fit, so zooming out never shrinks the photo below the window.
const MAX_ZOOM: f32 = 64.0;

/// Side of a grid cell, in egui points. Smaller than
/// [`crate::jobs::thumbnail::THUMB_PX`] so HiDPI displays get real pixels to draw.
pub(crate) const GRID_CELL_PT: f32 = 192.0;

/// Whether the Grid toolbar shows the Eyes-closed filter. Off because no real
/// photo set has checked `CLOSED_EYE_RATIO`.
pub(crate) const SHOW_EYES_FILTER: bool = false;

/// `prefs` key for the macOS RAW tone curve setting, "on" or "off".
#[cfg(target_os = "macos")]
const APPLE_TONE_CURVE_PREF: &str = "apple_tone_curve";

/// Whether the Loupe's info bar shows Show Selection and Invert. The O keys
/// work either way.
pub(crate) const SHOW_SELECTION_BUTTONS: bool = false;

/// Longest-side bounds for the loupe's screen-fit preview decode. The minimum
/// keeps it sharper than a thumbnail. The maximum stops a 5K display from
/// asking for a decode nearly as costly as the full image.
const PREVIEW_MIN: u32 = 1024;
const PREVIEW_MAX: u32 = 4096;
/// The preview target rounds up to a multiple of this, so resizing the window
/// doesn't request a new decode on every pixel.
const PREVIEW_QUANTUM: u32 = 512;

/// How long to wait before redrawing a frame the surface could not present.
/// Short enough that a revealed window draws without a visible lag, long
/// enough not to burn a core while it stays hidden.
const UNPRESENTED_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

/// Smallest touch-up radius in source-image pixels.
pub(crate) const TOUCHUP_MIN_PIXELS: f32 = 3.0;
pub(crate) const TOUCHUP_MAX_RADIUS: f32 = 0.15;
/// Default brush feather: the fraction of the patch radius used to blend the
/// correction into its edges.
const TOUCHUP_FEATHER: f32 = 1.0;
/// Both renderers clamp feather to this, so the brush stops here too.
pub(crate) const TOUCHUP_MIN_FEATHER: f32 = 0.02;

#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    Grid,
    Loupe,
}

/// One edge of the crop rectangle in texture space: `Left` is the low-x edge
/// of the unrotated image. Hit-testing maps edges to the screen through the
/// loupe transform, so they work on rotated images.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CropEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Copy, Clone)]
enum CropGrab {
    Edge(CropEdge),
    /// Moving the whole rectangle. Stores the pointer's texture uv and the
    /// rectangle at grab time, so the drag is anchor-relative and doesn't drift.
    Move {
        anchor: (f32, f32),
        rect0: Crop,
    },
}

/// The whole photo as a `fit_frame`.
const WHOLE_FRAME: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Crop-mode state, present only while crop mode is active. `rect` is in
/// normalized texture space and saves to `Adjustments.crop` as each edit
/// lands.
/// While cropping, the GPU draws the full frame and egui draws the mask.
pub struct CropDraft {
    rect: Crop,
    /// `None` when no drag is in progress.
    grab: Option<CropGrab>,
    /// Texture-space pixel aspect ratio (w/h) captured at grab time, for
    /// Shift-lock under `CropAspect::Custom`.
    grab_aspect: f32,
    aspect: CropAspect,
    /// The draft's shape on screen. Only fixed, non-square ratios read it.
    orientation: CropOrientation,
    /// Degrees the photo turns before `rect` applies. `rect` is in the
    /// straightened canvas, so it stays inside the turned photo.
    straighten: f32,
    straighten_tool: StraightenTool,
    /// The Develop tab to go back to when crop mode ends.
    return_tab: DevelopTab,
}

/// The Straighten tool inside crop mode. A line is drawn in the draft's
/// canvas uv, so it reads the angle the photo shows on screen.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum StraightenTool {
    Off,
    /// On, waiting for the first drag.
    Ready,
    Line {
        from: (f32, f32),
        to: (f32, f32),
    },
}

const FULL_CROP: Crop = Crop {
    left: 0.0,
    top: 0.0,
    right: 1.0,
    bottom: 1.0,
};

/// The UI region that receives arrow and Enter keys. `Toolbar` and `Filmstrip`
/// are chrome, reached only with F6 / Shift+F6, which toggles between them and
/// the last focused main region. The main chain
/// (`Folders` > `Grid` > `Detail` > `Develop`) is walked with Enter and
/// Escape. `Detail` is the Loupe with the Develop panel closed. Region cycling uses F6, not Tab, because egui_winit
/// always consumes Tab for its own widget focus.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    Toolbar,
    Folders,
    Grid,
    Detail,
    Filmstrip,
    Develop,
}

/// Chrome regions F6 steps through before wrapping back to the main region.
const CHROME_ORDER: [Region; 2] = [Region::Toolbar, Region::Filmstrip];

/// `Selected` means F6 landed on the region. `Entered` means a specific
/// control has the cursor. Enter, or the first arrow press in a control
/// region, enters. Escape returns to `Selected`. Grid arrows move the
/// selection without entering, so one Escape still leaves the grid.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FocusLevel {
    Selected,
    Entered,
}

/// What the loupe has uploaded to the GPU, and at which tier. `App::want` is
/// the path we want; `try_show` moves `shown` toward it.
enum Shown {
    Nothing,
    /// Placeholder shown while the preview decodes.
    Thumb(PathBuf),
    /// The screen-fit preview: `(path, target, actual longest side)`. The
    /// target detects a resize that wants a new size. The actual size detects
    /// the full-quality decode replacing the fast Speed pass at the same target.
    Preview(PathBuf, u32, u32),
    /// Full resolution, fetched only after the user zooms in.
    Full(PathBuf),
}

impl Shown {
    fn path(&self) -> Option<&Path> {
        match self {
            Shown::Nothing => None,
            Shown::Thumb(p) | Shown::Preview(p, _, _) | Shown::Full(p) => Some(p),
        }
    }

    fn is_full_of(&self, path: &Path) -> bool {
        matches!(self, Shown::Full(p) if p == path)
    }

    /// True when re-uploading this preview would change nothing.
    fn is_preview_of(&self, path: &Path, target: u32, actual: u32) -> bool {
        matches!(self, Shown::Preview(p, t, a) if p == path && *t == target && *a == actual)
    }
}

/// Which decode the Loupe shows, for the signal bars beside the file name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ShownTier {
    /// The grid thumbnail, while a sharper decode loads.
    Thumb,
    /// The camera's JPEG stored inside the file, at any size.
    Embedded,
    /// A decode of the image data, smaller than full resolution.
    Preview,
    /// The full-resolution decode.
    Full,
}

/// Native decode is fast enough that the loupe never blanks while loading.
/// The wasm32 version lives in `app/web.rs`.
#[cfg(not(target_arch = "wasm32"))]
impl App {
    fn loupe_is_loading(&self) -> bool {
        false
    }
}

/// Progress of an in-flight background export batch. `Some` from the moment
/// jobs are submitted until the last outcome is drained.
pub(crate) struct ExportProgress {
    done: usize,
    total: usize,
    errors: usize,
    last_err: Option<String>,
    /// The batch goes to an Immich server, so the toast says "Uploading".
    uploading: bool,
    /// Uploads the server already had.
    duplicates: usize,
    /// Uploads whose star rating the server refused, and why the last one was.
    unrated: usize,
    last_rating_err: Option<String>,
    /// The album the batch goes into, and the assets it uploaded so far.
    #[cfg(not(target_arch = "wasm32"))]
    album: crate::export::AlbumChoice,
    #[cfg(not(target_arch = "wasm32"))]
    asset_ids: Vec<String>,
}

/// A finished subject-segmentation run: the path it was computed for, and the
/// mask or the reason there isn't one.
pub(crate) type SelectionOutcome = (PathBuf, Result<crate::scoring::segmentation::Mask, String>);

/// An action waiting on its confirm dialog. While one is open it owns the
/// keyboard, and only one can be open at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingConfirm {
    Bulk(ui::BulkKind),
    DeletePreset(u64),
    DeleteGroup {
        focus: Option<ui::Role>,
    },
    /// Trash the members picked in the Loupe's Compare pane.
    DeletePicks,
}

/// What a status toast reports, which sets its colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusKind {
    Success,
    Error,
    Progress,
    /// Neither a result nor progress, such as a batch the user stopped.
    Info,
}

/// A wasm32 folder navigation waiting on its async subfolder listing.
/// `Open` toggles expansion and loads the folder, like native `open_folder`.
/// `Load` swaps the grid, like native `load_folder`.
#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone)]
pub(crate) enum WebPendingNav {
    Open(PathBuf),
    Load(PathBuf),
}

/// Which module the Develop panel shows under the histogram.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum DevelopTab {
    /// Tone, color, and detail sliders.
    Sliders,
    /// Crop mode: the tab shows exactly while `cropping()`.
    Crop,
    /// Touch Up and future local adjustments.
    Masks,
}

/// How many photos the Develop sliders act on, which sets how they draw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DevelopScope {
    /// Nothing selected: every control is off.
    None,
    /// One photo: the sliders show and set its values.
    One,
    /// Several photos: each slider steps every photo's own value.
    Many,
}

/// One of the step buttons a slider has while several photos are selected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SliderStep {
    BigDown,
    Down,
    Reset,
    Up,
    BigUp,
}

impl SliderStep {
    pub(crate) const ALL: [SliderStep; 5] = [
        SliderStep::BigDown,
        SliderStep::Down,
        SliderStep::Reset,
        SliderStep::Up,
        SliderStep::BigUp,
    ];

    /// How many of the slider's keyboard steps this button moves, or `None`
    /// for Reset.
    pub(crate) fn steps(self) -> Option<f32> {
        match self {
            SliderStep::BigDown => Some(-5.0),
            SliderStep::Down => Some(-1.0),
            SliderStep::Reset => None,
            SliderStep::Up => Some(1.0),
            SliderStep::BigUp => Some(5.0),
        }
    }
}

/// Whether Remove Chromatic Aberration is on for the photos the panel acts
/// on. A photo being measured counts as on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CaState {
    Off,
    /// On for some of the photos.
    Mixed,
    On,
}

/// The page that stands in the right panel for Develop's, when one does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SidePage {
    /// Develop's own page, while Develop is open.
    Develop,
    /// The photo's metadata.
    Info,
    /// Every preset, to apply to the selection.
    Presets,
}

/// An icon on the right-edge rail: the presets, a Develop page, the photo's
/// metadata, or the group's Compare pane. At most one is lit, and clicking
/// the lit one turns it off.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum RailItem {
    Presets,
    Info,
    Develop(DevelopTab),
    GroupCompare,
    Export,
}

impl RailItem {
    /// Whether the Grid's rail has it. Crop, Masks and Compare work on the
    /// Loupe's photo.
    pub(crate) fn in_grid(self) -> bool {
        matches!(
            self,
            RailItem::Presets
                | RailItem::Info
                | RailItem::Develop(DevelopTab::Sliders)
                | RailItem::Export
        )
    }
}

impl From<DevelopTab> for RailItem {
    fn from(tab: DevelopTab) -> Self {
        RailItem::Develop(tab)
    }
}

/// What a click on the Loupe image does, besides panning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoupeTool {
    None,
    /// The next click solves temp and tint to make that pixel neutral.
    WbPicker,
    /// Clicks add spot-heal touch-ups.
    TouchUp,
    /// A drag draws a new mask of this shape.
    Mask(masks::MaskKind),
}

/// A grid thumbnail on the GPU. The size travels with the id because the
/// renderer does not keep one, and every cell needs it to letterbox the photo
/// in its square.
#[derive(Clone, Copy)]
pub(crate) struct ThumbTexture {
    pub id: egui::TextureId,
    pub width: u32,
    pub height: u32,
    /// The edit signature baked into it. A cell keeps drawing a texture
    /// whose edit is out of date until the new bake replaces it.
    pub sig: u64,
}

/// A finished background sidecar load: the navigation token it was requested
/// under, its place in the sidecar write order, and the records.
pub(crate) type FolderStoreLoadResult = (
    u64,
    crate::persist::folder_store::LoadMark,
    folder_store::Loaded,
);

/// A folder's signal cache as loaded off the UI thread, with what it knows
/// about each playlist photo whose file has not changed since.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type SignalLoad = (
    crate::persist::signalcache::SignalCache,
    Vec<(PathBuf, crate::persist::signalcache::PhotoSignals)>,
);

pub(crate) struct App {
    pub(crate) window: Option<Arc<Window>>,
    /// The Loupe's full-screen view, while it is on.
    fullscreen: Option<fullscreen::Shown>,
    pub(crate) renderer: Option<Renderer>,
    /// Group compare's pane: its tiles, zoom square, view and picks.
    group_compare: group_compare::GroupCompare,
    /// Last adjustments handed to the GPU. Tests run without a renderer, so
    /// this is the only way to assert what the loupe would actually show.
    #[cfg(test)]
    pub(crate) pushed_adj: Option<Adjustments>,
    /// How many masks the last push handed the GPU.
    #[cfg(test)]
    pub(crate) pushed_masks: usize,
    pub(crate) loader: Option<Loader>,
    /// `None` until the window is created, and on targets that cannot spawn
    /// threads.
    score_pool: Option<crate::jobs::score::ScorePool>,
    /// The photos a "Score photos" run has left. `None` when none is running.
    score_job: Option<crate::jobs::photo_job::PhotoJob>,
    /// Geotagging from GPX tracks: the run, its prompts and forms.
    #[cfg(not(target_arch = "wasm32"))]
    geotag: geotag::Geotag,
    /// "Index for Search": the catalog's index, its worker and the model
    /// download.
    #[cfg(not(target_arch = "wasm32"))]
    search: search::Search,
    /// Indexing the whole catalog while the user is not busy.
    #[cfg(not(target_arch = "wasm32"))]
    auto_index: auto_index::AutoIndex,
    /// The export form, its settings and the exports it started.
    exports: export::Exports,
    /// The running version and the newest release known, for the update cue.
    update: crate::update::UpdateState,
    /// The running bulk delete, if any. `pub(crate)` because the frame loop
    /// polls it.
    pub(crate) bulk_delete: Option<bulk_delete::BulkDelete>,

    /// `Renderer::new` is async because WebGPU device setup is a browser
    /// Promise. wasm32 can't block the main thread, so `resumed()` spawns it
    /// and this channel returns the renderer to `about_to_wait`. Native blocks
    /// with `pollster` instead.
    #[cfg(target_arch = "wasm32")]
    pub(crate) renderer_init_tx: Sender<(Renderer, winit::dpi::PhysicalSize<u32>)>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) renderer_init_rx: Receiver<(Renderer, winit::dpi::PhysicalSize<u32>)>,

    playlist: Option<Playlist>,

    /// Path we want shown in the loupe (may still be decoding).
    want: Option<PathBuf>,
    shown: Shown,
    /// The mode `sync_loupe_tiers` last saw, so leaving the Loupe is acted on
    /// once, whichever of the many paths changed `mode`.
    tiers_mode: ViewMode,
    /// Where `shown`'s pixels came from.
    shown_origin: crate::jobs::thumbnail::Origin,
    /// A file or folder requested before the window and renderer existed.
    pub(crate) pending_initial: Option<PathBuf>,
    /// Set when startup left no window to show (window or GPU setup failed), so
    /// `main` can exit non-zero instead of falling off the end as success.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) startup_error: Option<String>,
    /// The last session saved, which the next launch restores.
    session: Option<session::Session>,
    /// The browser build's file handles, channels and decode bookkeeping.
    #[cfg(target_arch = "wasm32")]
    web: web::Web,

    pub(crate) mode: ViewMode,
    /// `pub(crate)` because the frame loop drives its write queue directly.
    pub(crate) folder_store: FolderStore,
    /// The background sidecar scan in flight.
    folder_store_load: folder_store::FolderStoreLoad,
    ratings: HashMap<PathBuf, u8>,
    /// Per-image develop edits. Holds only non-identity edits.
    edits: HashMap<PathBuf, Adjustments>,
    /// Undo for `edits`. `put_edit` records into it.
    history: history::EditHistory,
    touchups: HashMap<PathBuf, Vec<TouchUp>>,
    /// Per-image local adjustment masks. Holds only non-empty lists.
    masks: HashMap<PathBuf, Vec<Mask>>,
    /// Which coverage answers each photo's detected-mask targets, as the
    /// sidecars record it. Holds only photos with a detection.
    detections: HashMap<PathBuf, crate::develop::Detections>,
    /// The detections and coverage loads in flight or in memory. See
    /// `app/coverage.rs`.
    pub(crate) coverage: coverage::CoverageStore,
    /// The shown photo's fill patches, loading or loaded, for the Loupe.
    pub(crate) patches: fill::PatchStore,
    /// The Settings ▸ ComfyUI choices, the server's liveness and the model
    /// downloads. See `app/comfy.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) comfy: comfy::Comfy,
    /// The Assistant panel and its agent. See `app/assistant.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) assistant: assistant::Assistant,
    /// Touch Up's Generative brush. See `app/generative.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    generative: generative::Generative,
    /// The detected mask's coverage the Loupe tints right now, with its
    /// invert, so a frame that changes neither uploads nothing.
    mask_overlay: Option<(crate::develop::RasterId, bool)>,
    /// Loupe click tool. Crop mode (`cropping()`) turns it off.
    tool: LoupeTool,
    touchup_radius: f32,
    touchup_feather: f32,
    touchup_opacity: f32,
    touchup_selected: Option<usize>,
    /// The mask the Masks page and the Loupe overlay edit. See
    /// `App::selected_mask`.
    mask_selected: Option<usize>,
    /// What the mask Brush paints with.
    brush: masks::BrushSettings,
    /// The brush stroke from press to release. See `masks::Painting`.
    painting: Option<masks::Painting>,
    /// See `masks::KeptRaster`.
    kept_raster: Option<masks::KeptRaster>,
    /// O hides the spot circles in Touch Up to judge the fix unobstructed.
    touchup_spots_hidden: bool,
    /// Per-image spots or fills as they were before each Touch Up change,
    /// newest last, so Undo can step back through them.
    touchup_undo: HashMap<PathBuf, Vec<fill::TouchStep>>,
    develop_open: bool,
    develop_tab: DevelopTab,
    /// The shown photo's pixel sample and the histogram binned from it.
    hist: histogram::Histogram,
    /// Photo whose edit is not yet written to its sidecar. See
    /// `save_edit_unless_dragging`.
    unsaved_edit: Option<PathBuf>,
    /// Other selected photos a slider change was synced onto, written with
    /// `unsaved_edit`.
    unsaved_synced: BTreeSet<PathBuf>,
    #[cfg(target_arch = "wasm32")]
    unsaved_edit_kind: &'static str,
    /// Active star filter. `None` shows all.
    filter: Option<(Cmp, u8)>,
    /// The grid's flag filter, applied with the star filter.
    flag_filter: FlagSet,
    /// The grid's color label filter: a photo with any of these labels
    /// shows. Empty shows all.
    label_filter: Vec<crate::sidecar::ColorLabel>,
    /// Stacks the Grid shows member by member. Kept for the folder's
    /// session only.
    expanded_stacks: std::collections::HashSet<crate::persist::groups::GroupId>,
    /// Comparator used when a star level is clicked. Stays set across "All".
    filter_cmp: Cmp,
    sort_order: SortOrder,
    slideshow_settings: SlideshowSettings,
    /// Whether `visible` is in playlist order, so it can be binary-searched.
    visible_in_order: bool,
    /// [`FolderStore::sort_revision`] when the Grid was last ordered.
    sorted_revision: u64,
    /// Indices into `playlist.entries()` that pass the current filter.
    visible: Vec<usize>,
    /// The photos behind `visible`, a group's cell counting each member.
    shown_photos: usize,
    /// Position within `visible` of the current selection. `None` in the Grid
    /// before the user clicks or arrows. The Loupe always has a selection.
    sel: Option<usize>,
    /// Multi-selection, as positions within `visible`. When non-empty it
    /// contains `sel`. Bulk operations act on this set.
    selected: BTreeSet<usize>,
    /// Shift range-selection anchor, as a position within `visible`.
    anchor: Option<usize>,
    /// Wheel delta over the filmstrip not yet large enough to step one photo.
    filmstrip_scroll_accum: f32,
    /// Columns the grid laid out last frame, for Up/Down moves.
    grid_cols: usize,
    /// Cell range `[start, end)` visible in the grid last frame. Only these
    /// load thumbnails, so huge folders stay cheap.
    grid_range: (usize, usize),
    /// Where the Grid scrolls on its next frame, if anywhere.
    grid_scroll: Option<results::GridScroll>,
    /// A catalog search's page, while its photos are on show.
    #[cfg(not(target_arch = "wasm32"))]
    results: Option<results::ResultsPage>,
    /// The place to put back when the folder just returned to has loaded.
    #[cfg(not(target_arch = "wasm32"))]
    returning: Option<results::Return>,
    /// Where the Grid or the filmstrip drew each cell last frame.
    cell_rects: Vec<(usize, egui::Rect)>,
    /// Where each of those cells drew its stack badge.
    badge_rects: Vec<(usize, egui::Rect)>,
    /// The filmstrip's equivalent of `grid_range`.
    strip_range: (usize, usize),
    /// Thumbnail textures keyed by (path, THUMB_PX), each carrying the edit
    /// signature baked into it. An edit changes the signature, which queues a
    /// re-bake; the stale texture stays on screen until the bake replaces it.
    /// Pruned to the working set each frame.
    ///
    /// The renderer owns the GPU side, so dropping an entry here is not enough;
    /// `sync_thumb_textures` hands every pruned id back to `Renderer::free_thumb`.
    thumb_tex: HashMap<(PathBuf, u32), ThumbTexture>,
    /// Each thumbnail's width over height, kept after its texture is dropped
    /// so a filmstrip cell keeps its width when it scrolls back into view.
    thumb_aspect: HashMap<PathBuf, f32>,
    /// The filmstrip's cell positions, built from `visible` and
    /// `thumb_aspect`. `None` when `visible` has changed since.
    strip_layout: Option<std::sync::Arc<thumbs::StripLayout>>,
    /// `thumb_aspect` has changed since `strip_layout` was built.
    strip_aspects_changed: bool,

    /// The folder's derived signals as they were left last session. Seeded
    /// into the four maps below when a folder opens, and written back as new
    /// ones are computed. A cache, never user data: see `src/signalcache.rs`
    /// for why it is not part of `ImageRecord`.
    pub(crate) signals: crate::persist::signalcache::SignalCache,
    /// The folder's cache file loading on another thread, with the entries it
    /// holds for the playlist already checked against the files. While this is
    /// `Some`, `signals` is a detached stand-in. See `adopt_signal_cache`.
    #[cfg(not(target_arch = "wasm32"))]
    signal_load_rx: Option<Receiver<SignalLoad>>,

    /// Capture time per path, from EXIF or mtime. `Some(None)` means the read
    /// found no time, so it isn't requested again.
    capture_times: HashMap<PathBuf, Option<SystemTime>>,
    /// What the Modified, Size and Shutter sorts read, per path, once read.
    sort_meta: HashMap<PathBuf, crate::decode::image_decode::SortMeta>,
    /// When the Grid last sorted for arriving capture times or sort metadata.
    /// See `on_capture_times`.
    last_meta_sort: Option<Instant>,
    /// What `request_working_thumbs` last asked the loader for and answered.
    /// See `thumbs::WorkingThumbs`.
    working_thumbs: Option<thumbs::WorkingThumbs>,
    /// Group Bursts' photos while their capture times are read.
    burst_scan: Option<Vec<PathBuf>>,

    /// The running Auto Tone batch.
    autotone: autotone::AutoTone,

    /// Face analysis of grouped photos, and the eyes-closed filter it feeds.
    faces: faces::Faces,
    selection_on: bool,
    /// Highlight the background instead of the subject.
    selection_invert: bool,
    /// Subject mask for the photo in the Loupe, tagged with its path so a stale
    /// result can be dropped. Never saved to the folder store. Only the photo on
    /// screen gets one, since segmentation is too heavy to run per folder.
    current_selection: Option<(PathBuf, crate::scoring::segmentation::Mask)>,
    selection_pending: Option<PathBuf>,
    /// Remove Chromatic Aberration's measurement in flight.
    optics: optics::Optics,
    selection_tx: Sender<SelectionOutcome>,
    selection_rx: Receiver<SelectionOutcome>,

    /// Zoom as a multiple of the fit scale (`1.0` is fitted). Fit-relative so
    /// swapping decode tiers leaves the on-screen transform unchanged.
    zoom_rel: f32,
    pub(crate) pan: (f32, f32), // screen-space pixel coords of the image's top-left corner
    pub(crate) win_size: (f32, f32),
    /// Panel pixels per drawn pixel, below 1.0 in a macOS scaled display
    /// mode (`shell::display::panel_scale`).
    pub(crate) panel_scale: f32,
    /// The display `panel_scale` was read from.
    pub(crate) panel_monitor: Option<winit::monitor::MonitorHandle>,
    /// True while the view is auto-fit, so a resize re-fits.
    pub(crate) fitted: bool,
    /// The part of the photo (left, top, right, bottom, in display UV) that
    /// `zoom_rel` was last measured against: the crop, or the whole frame.
    fit_frame: [f32; 4],
    /// Per-image rotation, in 90° clockwise steps (0..=3).
    rotations: HashMap<PathBuf, u8>,
    /// The viewport rect (physical px) the loupe drew into last frame.
    loupe_viewport: Option<(u32, u32, u32, u32)>,
    /// The crop being edited, and the overlay it draws with.
    crop: crop::CropState,
    /// Before/after split. The left half keeps crop and rotation but no tone edits.
    compare: bool,
    /// Camera and exposure metadata for the info panel. Memory only, read from
    /// the file as each image is shown.
    exif_cache: HashMap<PathBuf, image_decode::ImageMetadata>,
    apple_photos: apple_photos::ApplePhotos,

    /// True pixel size (display orientation) of the photo in `want`. All loupe
    /// zoom, pan, and crop math uses this, not the uploaded texture's size, so
    /// "100%" means the same thing across thumbnail, preview, and full tiers.
    /// Read from image properties by `on_exif_info`; `None` until then.
    source_size: Option<(u32, u32)>,

    pending_confirm: Option<PendingConfirm>,

    /// What Copy Settings last copied.
    copied_settings: Option<folder_store::CopiedSettings>,
    /// The open Copy Settings dialog: the photo and the items ticked.
    copy_dialog: Option<(PathBuf, crate::develop::copy::CopyItems)>,
    /// The items Copy Settings remembers: the preference, read once.
    copy_items: Option<crate::develop::copy::CopyItems>,

    /// The named-look library, global to the app rather than per folder.
    presets: crate::persist::presets::PresetStore,
    /// Open name prompt: the edit buffer, and which preset it renames (`None`
    /// is a new one).
    preset_name_edit: Option<(String, Option<u64>)>,
    /// The catalog's preset folders, each with its last scan.
    preset_folders: Vec<(PathBuf, presets::FolderState)>,
    /// The latest scan's results. A rescan replaces it, so an older scan's
    /// results are dropped with its receiver.
    preset_scan: Option<presets::ScanHandle>,
    /// The browser's Add preset folder… picker, while it is open: the kept
    /// name of the folder picked.
    #[cfg(target_arch = "wasm32")]
    preset_pick: Option<Receiver<Result<PathBuf, String>>>,

    show_help: bool,
    show_settings: bool,
    /// The guided tour's shown stop, an index into `ui::tour::TourStep::ALL`.
    tour: Option<usize>,
    /// Which page fills the right panel when it isn't Export's. Session only.
    side_page: SidePage,

    /// Toast message and when it was set.
    status: Option<(StatusKind, String, Instant)>,

    /// Redraw retries pause while the window is hidden or minimized.
    pub(crate) occluded: bool,
    /// When egui next wants a frame, from the last frame's repaint delay.
    /// `about_to_wait` redraws once it passes, so an animation (a modal's
    /// fade, a collapsing header) finishes with no input to wake the loop.
    pub(crate) repaint_at: Option<Instant>,
    /// Control requests waiting on the frame loop.
    control: control::Pending,

    /// The open catalog: the tops of the folder tree, sorted, every folder
    /// the user has added and an opened file's parent, plus the marks copy.
    /// Remembered across launches, natively on disk and on the web in
    /// IndexedDB. `pub(crate)` because the frame loop drives its write queue
    /// directly.
    pub(crate) catalog: crate::persist::catalog::Catalog,
    /// The folder store's `marks_revision` the catalog's copy last took.
    marks_synced: u64,
    /// When `sync_marks` last projected the folder's marks, for the frame
    /// loop's debounce.
    marks_synced_at: Option<Instant>,
    /// Catalogs opened before, newest first, for the Folders heading.
    #[cfg(not(target_arch = "wasm32"))]
    recent_catalogs: Vec<crate::persist::catalog::CatalogRef>,
    /// The Folders list an older build kept in the session, saved with it
    /// until a default catalog on disk holds it. Empty once one does.
    legacy_folders: Vec<PathBuf>,
    /// Why launch did not open the catalog asked for. Shown as a toast on
    /// the first frame, so its clock starts when someone can see it.
    launch_notice: Option<String>,
    /// Roots that weren't a folder when last checked, such as an unplugged
    /// drive's. They stay listed so the user can remove them.
    missing_roots: HashSet<PathBuf>,
    /// Folders of photos opened from Finder that the user would not let the
    /// sandboxed app into, so more photos from one don't ask again.
    #[cfg(not(target_arch = "wasm32"))]
    declined_folders: HashSet<PathBuf>,
    /// The folder shown in the grid, and also the tree's keyboard cursor.
    /// Moving in the tree loads the folder in the same step.
    folder_sel: Option<PathBuf>,
    /// The folder the user has open, which bounds what an agent may touch
    /// (`agent.rs`). Every folder change moves it except an agent's.
    folder_anchor: Option<agent::Anchor>,
    expanded: HashSet<PathBuf>,
    /// Immediate subdirectories, listed on demand and again whenever the
    /// folder's parent is reopened.
    subdirs: HashMap<PathBuf, Vec<PathBuf>>,
    /// Folders whose cached listing predates their parent's last reopening.
    /// `prime_visible_subdirs` lists them again as they scroll into the tree.
    stale_subdirs: HashSet<PathBuf>,

    /// The region that receives arrow and Enter keys.
    focus: Region,
    /// The last focused main-chain region. F6 and Escape return here from chrome.
    main_focus: Region,
    focus_level: FocusLevel,
    /// Keyboard-focused Develop slider, an index into `develop::SLIDERS`.
    develop_focus: usize,
    /// Which of hue, saturation and luminance the Color Mixer shows.
    mixer_axis: crate::develop::ColorAxis,
    /// The Sliders page's folded sections, for this session.
    collapsed_sections: crate::develop::Sections,
    /// The Color Grading wheel whose sliders show.
    grade_zone: crate::develop::Zone,
    toolbar_focus: usize,

    pub(crate) cursor: (f64, f64),
    pub(crate) modifiers: ModifiersState,
    pub(crate) space_down: bool,
    /// Whether the current Space hold started a drag, so its release is not a tap.
    pub(crate) space_panned: bool,
    pub(crate) dragging: bool,
    pub(crate) last_drag: (f64, f64),

    pub(crate) egui_ctx: egui::Context,
    pub(crate) egui_state: Option<egui_winit::State>,
}

mod accessors;
mod adjust;
pub(crate) mod agent;
pub(crate) mod apple_photos;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod assistant;
#[cfg(not(target_arch = "wasm32"))]
mod auto_index;
mod autotone;
mod bulk_delete;
mod bursts;
mod catalog;
#[cfg(not(target_arch = "wasm32"))]
mod comfy;
mod commands;
mod control;
mod coverage;
mod crop;
mod folder_store;
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
mod photos_send;
pub(crate) use accessors::FlagCoverage;
pub(crate) use crop::{CropAspect, CropOrientation, CropOverlay};
pub(crate) use folder_store::flag_name;
pub(crate) use group_compare::{
    compare_claims_pane, compare_zoom_uv, GroupView, PickHow, TileFidelity, COMPARE_PAGE,
    COMPARE_SELECTION_MAX,
};
mod export;
mod faces;
mod feedback;
mod fill;
mod folders;
mod fonts;
mod fullscreen;
#[cfg(not(target_arch = "wasm32"))]
mod generative;
#[cfg(not(target_arch = "wasm32"))]
mod geotag;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use geotag::{
    camera_label, override_download_timeout, CameraClock, CameraKey, PickKind,
};
mod slideshow;
pub(crate) use slideshow::SlideshowSettings;
mod group_compare;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use export::ImmichLink;
pub(crate) use export::IMMICH_OFFERED;
mod histogram;
mod history;
mod keys;
mod loupe;
mod masks;
#[cfg(target_os = "macos")]
mod menu;
mod nav;
mod optics;
mod presets;
mod results;
mod score;
mod search;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use auto_index::Input;
pub(crate) use search::OFFERED as SEARCH_OFFERED;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use search::{models_dir, override_models_dir};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use search::{SearchQuestion, SearchScope};
mod session;
mod sort;
mod state;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use comfy::ModelState;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use comfy::OFFERED as COMFY_OFFERED;
pub(crate) use coverage::{Failure, MaskStatus};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use fill::{GenerativeView, JobView};
pub(crate) use masks::{BrushSettings, MaskKind, BRUSH_MAX_RADIUS};
pub(crate) use presets::FolderState;
pub(crate) use results::GridScroll;
pub(crate) use sort::{GridSort, SortOrder};
pub(crate) use state::{PhotoList, State};
#[cfg(test)]
pub(crate) mod test_support;
mod thumbs;
mod tour;
mod update;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
mod web_catalog;
#[cfg(target_arch = "wasm32")]
pub(crate) use web::browser_is_mac;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use auto_index::Pause as AutoIndexPause;
#[cfg(all(feature = "hotpath", not(target_arch = "wasm32")))]
pub(crate) use thumbs::{grid_working_range, load_order, strip_working_range};

impl App {
    /// Render RAWs with Apple's tone curve or without it, remember the
    /// choice, and decode the Loupe's photos again under it.
    #[cfg(target_os = "macos")]
    fn set_apple_tone_curve(&mut self, on: bool) {
        crate::decode::image_decode::set_apple_tone_curve(on);
        // A test must never write the developer's own settings.
        if !cfg!(test) {
            let value = if on { "on" } else { "off" };
            if let Err(e) = crate::persist::prefs::save(APPLE_TONE_CURVE_PREF, value) {
                eprintln!("[lightphotos] could not save the RAW tone curve: {e}");
            }
        }
        self.forget_loupe_decodes();
        // The old pixels stay up as the placeholder, so the photo doesn't
        // flash to its thumbnail, and whichever decode lands next replaces
        // them.
        if let Some(path) = self.shown.path().map(Path::to_path_buf) {
            self.shown = Shown::Thumb(path);
        }
        // Nothing is in flight to land and call it, so ask now.
        self.try_show();
        self.request_redraw();
    }

    pub(crate) fn new(initial: Option<PathBuf>) -> Self {
        // Before the Loader exists, so no decode runs under the default.
        // A test must never read the developer's own settings.
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(saved) = crate::persist::prefs::load(APPLE_TONE_CURVE_PREF) {
            crate::decode::image_decode::set_apple_tone_curve(saved.trim() != "off");
        }
        let folder_store = FolderStore::new();
        let egui_ctx = egui::Context::default();
        fonts::configure(&egui_ctx, None);
        crate::ui::font_size::init(&egui_ctx);
        crate::ui::theme::init(&egui_ctx);
        let (selection_tx, selection_rx) = std::sync::mpsc::channel();
        #[cfg(target_arch = "wasm32")]
        let (renderer_init_tx, renderer_init_rx) = std::sync::mpsc::channel();
        // A test must never read the developer's own session or catalog.
        #[cfg(test)]
        let (session, launch) = (None::<session::Session>, catalog::Launch::in_memory());
        #[cfg(not(test))]
        let (session, launch) = {
            let session = session::Session::load();
            let legacy = session
                .as_ref()
                .map_or(&[][..], |s| s.legacy_folders.as_slice());
            let launch = catalog::Launch::at_startup(legacy);
            (session, launch)
        };
        let legacy_folders = if launch.legacy_held {
            Vec::new()
        } else {
            session
                .as_ref()
                .map(|s| s.legacy_folders.clone())
                .unwrap_or_default()
        };
        let missing_roots = folders::missing_among(launch.catalog.folders());
        // The catalog launch opened is a recent one too, so the Folders
        // heading can switch back to it.
        #[cfg(not(target_arch = "wasm32"))]
        let recent_catalogs = {
            let mut recent = launch.recent;
            catalog::note_recent(&mut recent, launch.catalog.at());
            recent
        };
        let mut app = Self {
            window: None,
            fullscreen: None,
            renderer: None,
            #[cfg(test)]
            pushed_adj: None,
            #[cfg(test)]
            pushed_masks: 0,
            loader: None,
            score_pool: None,
            score_job: None,
            #[cfg(not(target_arch = "wasm32"))]
            geotag: geotag::Geotag::new(),
            #[cfg(not(target_arch = "wasm32"))]
            search: search::Search::default(),
            #[cfg(not(target_arch = "wasm32"))]
            auto_index: auto_index::AutoIndex::default(),
            exports: export::Exports::new(),
            update: {
                let mut update = crate::update::UpdateState::new();
                update.start_if_due();
                update
            },
            bulk_delete: None,
            playlist: None,
            want: None,
            shown: Shown::Nothing,
            tiers_mode: ViewMode::Grid,
            shown_origin: crate::jobs::thumbnail::Origin::Decoded,
            pending_initial: initial,
            #[cfg(not(target_arch = "wasm32"))]
            startup_error: None,
            session,
            #[cfg(target_arch = "wasm32")]
            web: web::Web::new(),
            mode: ViewMode::Grid,
            folder_store,
            folder_store_load: folder_store::FolderStoreLoad::new(),
            ratings: HashMap::new(),
            edits: HashMap::new(),
            history: history::EditHistory::default(),
            touchups: HashMap::new(),
            masks: HashMap::new(),
            detections: HashMap::new(),
            coverage: coverage::CoverageStore::new(),
            patches: fill::PatchStore::new(),
            #[cfg(not(target_arch = "wasm32"))]
            comfy: comfy::Comfy::load(),
            #[cfg(not(target_arch = "wasm32"))]
            assistant: assistant::Assistant::load(),
            #[cfg(not(target_arch = "wasm32"))]
            generative: generative::Generative::default(),
            mask_overlay: None,
            tool: LoupeTool::None,
            // Clamped up to TOUCHUP_MIN_PIXELS once an image is loaded.
            touchup_radius: 0.001,
            touchup_feather: TOUCHUP_FEATHER,
            touchup_opacity: 1.0,
            touchup_selected: None,
            mask_selected: None,
            brush: masks::BrushSettings::default(),
            painting: None,
            kept_raster: None,
            touchup_spots_hidden: false,
            touchup_undo: HashMap::new(),
            develop_open: false,
            develop_tab: DevelopTab::Sliders,
            hist: histogram::Histogram::new(),
            unsaved_edit: None,
            unsaved_synced: BTreeSet::new(),
            #[cfg(target_arch = "wasm32")]
            unsaved_edit_kind: "adjustment",
            filter: None,
            flag_filter: FlagSet::NOT_REJECTED,
            label_filter: Vec::new(),
            expanded_stacks: Default::default(),
            filter_cmp: Cmp::Gte,
            // A test must never read the developer's own settings.
            #[cfg(test)]
            sort_order: SortOrder::default(),
            #[cfg(not(test))]
            sort_order: SortOrder::load(),
            #[cfg(test)]
            slideshow_settings: SlideshowSettings::default(),
            #[cfg(not(test))]
            slideshow_settings: SlideshowSettings::load(),
            visible_in_order: true,
            sorted_revision: 0,
            visible: Vec::new(),
            shown_photos: 0,
            sel: None,
            selected: BTreeSet::new(),
            anchor: None,
            filmstrip_scroll_accum: 0.0,
            grid_cols: 1,
            grid_range: (0, 0),
            cell_rects: Vec::new(),
            badge_rects: Vec::new(),
            grid_scroll: Some(results::GridScroll::Top),
            #[cfg(not(target_arch = "wasm32"))]
            results: None,
            #[cfg(not(target_arch = "wasm32"))]
            returning: None,
            strip_range: (0, 0),
            thumb_tex: HashMap::new(),
            thumb_aspect: HashMap::new(),
            strip_layout: None,
            strip_aspects_changed: false,
            signals: crate::persist::signalcache::SignalCache::empty(),
            #[cfg(not(target_arch = "wasm32"))]
            signal_load_rx: None,
            capture_times: HashMap::new(),
            last_meta_sort: None,
            working_thumbs: None,
            sort_meta: HashMap::new(),
            burst_scan: None,
            autotone: autotone::AutoTone::new(),
            faces: faces::Faces::new(),
            selection_on: false,
            selection_invert: false,
            current_selection: None,
            selection_pending: None,
            optics: optics::Optics::new(),
            selection_tx,
            selection_rx,
            #[cfg(target_arch = "wasm32")]
            renderer_init_tx,
            #[cfg(target_arch = "wasm32")]
            renderer_init_rx,
            zoom_rel: 1.0,
            pan: (0.0, 0.0),
            win_size: (1.0, 1.0),
            panel_scale: 1.0,
            panel_monitor: None,
            fitted: false,
            fit_frame: WHOLE_FRAME,
            rotations: HashMap::new(),
            loupe_viewport: None,
            group_compare: group_compare::GroupCompare::new(),
            crop: crop::CropState::default(),
            compare: false,
            exif_cache: HashMap::new(),
            apple_photos: Default::default(),
            source_size: None,
            pending_confirm: None,
            copied_settings: None,
            copy_dialog: None,
            copy_items: None,
            // A test must never write the developer's own preset library.
            #[cfg(test)]
            presets: crate::persist::presets::PresetStore::in_memory(),
            #[cfg(not(test))]
            presets: crate::persist::presets::PresetStore::load(),
            preset_name_edit: None,
            preset_folders: Vec::new(),
            preset_scan: None,
            #[cfg(target_arch = "wasm32")]
            preset_pick: None,
            show_help: false,
            show_settings: false,
            tour: None,
            side_page: SidePage::Develop,
            status: None,
            occluded: false,
            repaint_at: None,
            control: control::Pending::default(),
            catalog: launch.catalog,
            marks_synced: 0,
            marks_synced_at: None,
            #[cfg(not(target_arch = "wasm32"))]
            recent_catalogs,
            legacy_folders,
            launch_notice: launch.fallback,
            missing_roots,
            #[cfg(not(target_arch = "wasm32"))]
            declined_folders: HashSet::new(),
            folder_sel: None,
            folder_anchor: None,
            expanded: HashSet::new(),
            subdirs: HashMap::new(),
            stale_subdirs: HashSet::new(),
            focus: Region::Folders,
            main_focus: Region::Folders,
            focus_level: FocusLevel::Selected,
            develop_focus: 0,
            mixer_axis: crate::develop::ColorAxis::Hue,
            collapsed_sections: crate::develop::Sections::NONE,
            grade_zone: crate::develop::Zone::Shadows,
            toolbar_focus: 0,
            cursor: (0.0, 0.0),
            modifiers: ModifiersState::empty(),
            space_down: false,
            space_panned: false,
            dragging: false,
            last_drag: (0.0, 0.0),
            egui_ctx,
            egui_state: None,
        };
        app.rescan_preset_folders(presets::Access::Quiet);
        app
    }

    /// Open a directory in the Grid with nothing selected, a file in the
    /// Loupe with its folder as the playlist, or a `*.lightphotos` catalog
    /// in place of the one open.
    pub(crate) fn open(&mut self, path: PathBuf) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(at) = crate::persist::catalog::CatalogRef::parse(&path) {
            self.open_catalog(at);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let found = std::fs::metadata(&path).and_then(|m| {
            if m.is_dir() && !self.gain_access(&path) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(m.is_dir())
        });
        #[cfg(not(target_arch = "wasm32"))]
        let is_dir = match found {
            Ok(is_dir) => is_dir,
            // Neither a folder nor a file: an unplugged drive, or a photo
            // deleted since the path was chosen. A listed root greys out in
            // the tree; anything else gets the error.
            Err(e) => {
                eprintln!("[lightphotos] open {}: {e}", path.display());
                if self.catalog.folders().contains(&path) {
                    self.missing_roots.insert(path);
                } else {
                    self.set_status(
                        StatusKind::Error,
                        (crate::i18n::t().open_folder_failed)(&e.to_string()),
                    );
                }
                self.request_redraw();
                return;
            }
        };
        #[cfg(target_arch = "wasm32")]
        let is_dir = self.web.has_dir(&path) || self.subdirs.contains_key(&path);
        self.teardown_loupe_state();
        eprintln!(
            "[lightphotos] open {}: {}",
            if is_dir { "dir" } else { "file" },
            path.display()
        );

        if is_dir {
            self.add_root(&path);
            self.reveal_folder(&path);
            #[cfg(not(target_arch = "wasm32"))]
            self.load_folder(path);
            #[cfg(target_arch = "wasm32")]
            {
                // Browser paths are synthetic, backed by directory handles
                // whose listing is async, so `Playlist::from_dir` can't run.
                if !self.subdirs.contains_key(&path) {
                    self.supersede_web_pending_nav();
                    self.defer_web_nav(WebPendingNav::Load(path.clone()));
                    self.request_dir_listing(&path);
                    self.mode = ViewMode::Grid;
                    self.normalize_focus();
                    self.request_redraw();
                    return;
                }
                self.apply_web_load_folder(path);
            }
            self.mode = ViewMode::Grid;
            self.normalize_focus();
            self.request_redraw();
        } else {
            // Root the tree at the parent so the Grid has a sidebar.
            if let Some(parent) = path.parent() {
                let parent = parent.to_path_buf();
                // Turned down, the photo opens alone and read-only, and its
                // folder isn't listed.
                #[cfg(not(target_arch = "wasm32"))]
                let listed = if self.declined_folders.contains(&parent) {
                    crate::shell::access::reachable(&parent)
                } else {
                    self.gain_access(&parent)
                };
                #[cfg(not(target_arch = "wasm32"))]
                if !listed {
                    self.declined_folders.insert(parent.clone());
                }
                #[cfg(target_arch = "wasm32")]
                let listed = true;
                if listed {
                    self.add_root(&parent);
                    self.reveal_folder(&parent);
                }
                // One photo: its folder, not the folders inside it.
                self.set_anchor(&parent, false);
                self.folder_sel = Some(parent);
            }

            let playlist = Playlist::from_file(&path);
            self.clear_folder_edit_state();
            self.seed_mirrors(&playlist);
            let start_index = playlist.position();
            let start = playlist.entry(start_index).map(Path::to_path_buf);
            self.playlist = Some(playlist);
            self.reset_eyes_filter();
            self.forget_search();
            self.recompute_visible();
            self.sel = match self.place_of(start_index) {
                nav::Place::Cell(p) => Some(p),
                // Behind a collapsed stack, or out under a filter whose
                // sidecars haven't loaded: still the photo opened.
                nav::Place::Hidden(_) | nav::Place::Gone => {
                    self.want = start;
                    None
                }
            };
            self.collapse_selection();
            self.mode = ViewMode::Loupe;
            self.develop_open = true;
            self.focus = Region::Detail;
            self.focus_level = FocusLevel::Selected;
            self.normalize_focus();
            self.load_selected();
            self.request_neighbors();
            self.request_redraw();
        }
    }

    /// Open a folder picker and load the choice. On the web the picker is
    /// async and `poll_folder_pick` receives the result. Native uses a modal dialog.
    fn open_folder_picker(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.request_folder_pick();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = crate::shell::dialog::pick_folder() {
            self.open(path);
        }
    }

    /// Leave any Loupe editing mode. Call before navigating, so input isn't
    /// captured by a mode meant for the previous image.
    fn teardown_loupe_state(&mut self) {
        self.abandon_crop_draft();
        self.put_down_loupe_tool();
        self.mask_selected = None;
    }

    /// Puts down the brush, the pickers and Touch Up.
    fn put_down_loupe_tool(&mut self) {
        self.tool = LoupeTool::None;
        self.touchup_selected = None;
    }

    /// List `dir`'s subfolders into `subdirs` if not cached. Async on wasm32.
    fn ensure_subdirs(&mut self, dir: &Path) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.subdirs.contains_key(dir) {
                self.subdirs
                    .insert(dir.to_path_buf(), crate::navigation::list_subdirs(dir));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            if !self.subdirs.contains_key(dir) {
                self.request_dir_listing(dir);
            }
        }
    }

    /// List `dir`'s subfolders again, replacing the cached listing. Async on
    /// wasm32, where the old listing stays until the new one lands.
    fn relist_subdirs(&mut self, dir: &Path) {
        #[cfg(not(target_arch = "wasm32"))]
        self.subdirs
            .insert(dir.to_path_buf(), crate::navigation::list_subdirs(dir));
        #[cfg(target_arch = "wasm32")]
        self.refresh_dir_listing(dir);
    }

    /// A folder is being opened: read its subfolders afresh, and mark theirs
    /// stale so each row's chevron is checked again as it shows.
    pub(super) fn rescan_children(&mut self, dir: &Path) {
        self.stale_subdirs.remove(dir);
        self.relist_subdirs(dir);
        let children = self.subdirs(dir).to_vec();
        self.stale_subdirs.extend(children);
    }

    /// List the subfolders of every row the tree shows that has no fresh
    /// listing, so each row knows whether it has a chevron. Lists at most
    /// `PER_FRAME` folders a frame.
    pub(crate) fn prime_visible_subdirs(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        const PER_FRAME: usize = 64;
        #[cfg(not(target_arch = "wasm32"))]
        let mut budget = PER_FRAME;
        for dir in self.visible_tree() {
            let fresh = self.subdirs.contains_key(&dir) && !self.stale_subdirs.contains(&dir);
            if fresh || self.is_missing_root(&dir) {
                continue;
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if budget == 0 {
                    self.request_redraw();
                    break;
                }
                budget -= 1;
            }
            #[cfg(target_arch = "wasm32")]
            {
                // Listings land through `poll_dir_listing`, which redraws and
                // so primes the next few.
                if self.prime_inflight_full() {
                    break;
                }
                // A kept root without a grant has no handle. Listing it
                // would ask the user for permission unprompted.
                if !self.web_root_allowed(&dir) {
                    continue;
                }
            }
            self.stale_subdirs.remove(&dir);
            self.relist_subdirs(&dir);
        }
    }

    /// Start loading a folder's saved ratings, edits, and rotations in the
    /// background. `poll_folder_store_load` copies them in when they land, so first
    /// paint never waits on the sidecars.
    fn seed_mirrors(&mut self, playlist: &Playlist) {
        self.leave_folder_for(playlist);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.results = None;
            self.returning = None;
        }
        if let Some(dir) = playlist.dir() {
            self.request_folder_store_load(dir, !playlist.entries().is_empty());
        }
    }

    /// Settle and forget what belongs to the photos on show, on the way to
    /// `playlist`.
    fn leave_folder_for(&mut self, playlist: &Playlist) {
        // The folder store moves on next, and the frame loop's debounce may
        // still hold the last folder's marks.
        self.sync_marks();
        self.finish_folder_jobs();
        let same = playlist.dir().is_some() && self.open_dir() == playlist.dir();
        if !same {
            self.forget_folder_decodes();
            self.expanded_stacks.clear();
            self.thumb_aspect.clear();
            // Read from the files, which may change while the user is away.
            self.exif_cache.clear();
            self.capture_times.clear();
            self.sort_meta.clear();
        }
        self.adopt_signal_cache(playlist);
    }

    /// Drops every Loupe decode, cached, queued or running, and has the
    /// Compare tiles waiting on a full ask again, since the one they wait on
    /// is gone. The one way to forget them, so the two cannot come apart.
    fn forget_loupe_decodes(&mut self) {
        if let Some(loader) = self.loader.as_mut() {
            loader.forget_loupe_decodes();
        }
        self.forget_compare_fulls_waiting();
        // The browser tracks its own Loupe decodes outside the loader; clear
        // their failed, retry and in-flight state the one place loupe decodes
        // are forgotten, so the two cannot come apart.
        #[cfg(target_arch = "wasm32")]
        self.web.forget_loupe();
    }

    /// [`App::forget_loupe_decodes`] for a folder change or close, which
    /// also drops what the tiers hold: another folder never shows it.
    /// `sync_loupe_tiers` sets the hold again from the new folder's photos.
    fn forget_folder_decodes(&mut self) {
        self.forget_loupe_decodes();
        if let Some(loader) = self.loader.as_mut() {
            loader.set_hold(Default::default());
            // A thumbnail that failed, or a file since replaced, must be tried
            // again in the new (or refreshed) folder, not held failed or stale
            // for the life of the process.
            loader.forget_thumb_failures();
        }
    }

    /// Settle the jobs that write to the folder showing, before the folder
    /// store they write to is replaced or closed.
    ///
    /// The rule: a job that writes a sidecar finishes across a folder change.
    /// Auto Tone, Remove Chromatic Aberration, scoring, GPX geotagging and
    /// bulk delete keep running, and each result lands in its own photo's
    /// sidecar, found by the photo's full path (`save_patch`,
    /// `FolderStore::patch_uncached`).
    /// The folder store's cache is keyed by file name, so no such job may
    /// write through it for a photo it does not hold. What a job cannot
    /// carry over is its undo step, since the folder change clears the
    /// history, so each job here only lets go of that. A new job of this kind
    /// must follow the same rule.
    fn finish_folder_jobs(&mut self) {
        self.autotone.leave_folder();
        self.optics.leave_folder();
        self.save_edit();
    }

    /// The browser has no GPX geotagging yet (see `geotag`).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pump_geotag(&mut self) -> bool {
        false
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn geotag_running(&self) -> bool {
        false
    }

    #[cfg(target_arch = "wasm32")]
    fn import_dialog_open(&self) -> bool {
        false
    }

    /// Leave the grid with nothing selected and no anchor.
    fn clear_selection(&mut self) {
        self.sel = None;
        self.selected.clear();
        self.anchor = None;
    }

    /// Drop the edit state that names the leaving folder's photos: the undo
    /// history, detected-mask coverage, the burst scan and the Touch Up undo
    /// stacks. Camera folders reuse file names (DSC_0001.NEF), so a group step
    /// or Touch Up kept across a folder change would otherwise be written into
    /// the new folder. Every route that opens a folder or a single file calls
    /// this, so none can leak these into another folder.
    fn clear_folder_edit_state(&mut self) {
        self.history.clear();
        self.coverage.clear();
        self.burst_scan = None;
        self.touchup_undo.clear();
        #[cfg(target_arch = "wasm32")]
        self.patches.clear();
    }

    /// Show `dir`'s images in the grid with nothing selected.
    #[cfg(not(target_arch = "wasm32"))]
    fn load_folder(&mut self, dir: PathBuf) {
        self.load_playlist(Playlist::from_dir(&dir), dir);
    }

    /// `load_folder` for an already-built playlist. The web build builds its
    /// playlist from directory handles, since it can't call `read_dir`.
    fn load_playlist(&mut self, playlist: Playlist, dir: PathBuf) {
        self.sync_apple_photos_month(&dir);
        #[cfg(target_arch = "wasm32")]
        crate::web::analytics::folder_opened(
            playlist.entries().len(),
            crate::web::samples::holds(&dir),
        );
        self.teardown_loupe_state();
        self.clear_folder_edit_state();
        self.seed_mirrors(&playlist);
        self.playlist = Some(playlist);
        self.reset_eyes_filter();
        self.forget_search();
        self.recompute_visible();
        self.clear_selection();
        self.set_anchor(&dir, true);
        self.folder_sel = Some(dir);
        self.update_window_title();
        self.start_grid(results::GridScroll::Top);
    }

    /// Draw a new playlist's Grid from `scroll`.
    fn start_grid(&mut self, scroll: results::GridScroll) {
        // `redraw` syncs textures against `grid_range` before layout updates
        // it. A range left from the old folder's scroll depth would drop the
        // textures actually on screen for a frame, so start at the top.
        self.grid_range = (0, 0);
        self.grid_scroll = Some(scroll);
        self.request_working_thumbs();
        self.request_redraw();
    }

    /// Paint one frame: run egui for the chrome, then submit the loupe image
    /// and egui paint jobs to the renderer in one wgpu submission.
    pub(crate) fn redraw(&mut self) {
        // Ahead of every path that can reach `present()`, including the
        // early return below: `presented` reads this frame's flag, and a
        // frame that never cleared it would report the last frame's photo.
        #[cfg(target_arch = "wasm32")]
        crate::web::analytics::begin_frame();
        self.sync_fullscreen();
        // Upload thumbnails before egui references them.
        self.sync_thumb_textures();
        self.sync_compare_tiles();
        self.frame_compare_on_faces();

        if self.hist.is_dirty() && self.develop_open {
            self.recompute_histogram();
        }

        if self.grid_develop_needs_load() {
            self.load_selected();
        }

        #[cfg(not(target_arch = "wasm32"))]
        self.sync_photo_labels();

        // Both readers dedupe in-flight requests, so asking every frame is cheap.
        if let Some(path) = self.metadata_to_read() {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(loader) = &mut self.loader {
                loader.request_exif(path);
            }
            #[cfg(target_arch = "wasm32")]
            self.request_web_exif(path);
        }

        let (Some(window), Some(mut state)) = (self.window.clone(), self.egui_state.take()) else {
            if let Some(r) = &mut self.renderer {
                r.render(None, None, None);
            }
            return;
        };

        let mut raw_input = state.take_egui_input(&window);
        // Drop Tab before egui sees it. Otherwise egui moves its own widget
        // focus and draws a focus ring, while Tab is already how the keyboard
        // moves between the controls of the focused region. The preset name
        // prompt is the only text field, it has one field and nothing to Tab
        // between, and it takes focus itself on the frame it opens.
        raw_input.events.retain(|e| {
            !matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::Tab,
                    ..
                }
            )
        });
        // The web build has no system clipboard in egui_winit, so its paste
        // carries only text copied inside the app. The browser's clipboard
        // arrives through `request_web_paste` instead.
        #[cfg(target_arch = "wasm32")]
        {
            raw_input
                .events
                .retain(|e| !matches!(e, egui::Event::Paste(_)));
            raw_input
                .events
                .extend(self.web.take_pastes().map(egui::Event::Paste));
        }

        let mut out = ui::FrameOutput::default();
        let full_output = self.egui_ctx.clone().run_ui(raw_input, |ui| {
            out = ui::draw(ui, self);
        });

        self.repaint_at = full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .and_then(|v| Instant::now().checked_add(v.repaint_delay));

        #[cfg(target_arch = "wasm32")]
        web::write_web_clipboard(&full_output.platform_output.commands);
        state.handle_platform_output(&window, full_output.platform_output);
        self.egui_state = Some(state);

        self.apply_ui_actions(out.actions);
        self.save_edit_unless_dragging();

        // Show folder store write failures, or the user loses the change silently.
        if self.folder_store.take_lockless_notice() {
            self.set_status(StatusKind::Info, crate::i18n::t().folder_lockless.into());
        }
        if let Some(notice) = self.folder_store.take_notice() {
            self.set_status(StatusKind::Info, notice);
        }
        if let Some(cause) = self.folder_store.take_error() {
            self.set_status(
                StatusKind::Error,
                (crate::i18n::t().edits_save_failed)(&cause),
            );
        }
        if let Some(message) = self.presets.take_error() {
            self.set_status(StatusKind::Error, message);
        }
        self.show_catalog_errors();

        let pixels_per_point = self.egui_ctx.pixels_per_point();
        let paint_jobs = self
            .egui_ctx
            .tessellate(full_output.shapes, pixels_per_point);

        // egui sets scissor rects from this size, so it has to be the
        // surface's own size: a scissor one pixel past it is a WebGPU
        // validation error that drops the whole frame.
        let size = match &self.renderer {
            Some(r) => r.surface_size(),
            None => {
                let s = window.inner_size();
                [s.width, s.height]
            }
        };
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size[0].max(1), size[1].max(1)],
            pixels_per_point,
        };

        // In Loupe, draw the image into egui's central rect, in physical pixels.
        let image_viewport = match self.mode {
            ViewMode::Loupe => out.loupe_rect.map(|r| {
                let x = (r.min.x * pixels_per_point).round().max(0.0) as u32;
                let y = (r.min.y * pixels_per_point).round().max(0.0) as u32;
                let w = (r.width() * pixels_per_point).round().max(0.0) as u32;
                let h = (r.height() * pixels_per_point).round().max(0.0) as u32;
                (x, y, w, h)
            }),
            ViewMode::Grid => Some((0, 0, 0, 0)),
        };

        if self.mode == ViewMode::Loupe && image_viewport != self.loupe_viewport {
            if self.fitted {
                self.loupe_viewport = image_viewport;
                if self.cropping() {
                    self.fit_for_crop();
                } else {
                    self.fit_to_window();
                }
            } else {
                // Manually zoomed: a resize should reveal more or less of
                // the image, not rescale it. Keep absolute `zoom()` fixed.
                let keep = self.zoom();
                self.loupe_viewport = image_viewport;
                let fs = self.fit_scale();
                if fs > 0.0 {
                    self.zoom_rel = keep / fs;
                }
                self.push_transform();
            }
        }

        // Compare mode draws the image twice in equal halves. An odd pixel
        // becomes a divider so both halves share one transform size.
        let mut primary_vp = image_viewport;
        let mut compare_vp = None;
        if self.compare && self.mode == ViewMode::Loupe {
            if let Some((x, y, w, h)) = image_viewport {
                if w >= 2 && h > 0 {
                    let half = w / 2;
                    let gap = w % 2;
                    self.push_compare();
                    primary_vp = Some((x, y, half, h));
                    compare_vp = Some((x + half + gap, y, half, h));
                }
            }
        }

        // While the web build decodes, draw nothing so the previous photo
        // doesn't show through. This overrides `primary_vp`, not
        // `image_viewport`, so the viewport change check above doesn't re-fit.
        // A zero-size viewport skips the draw and leaves the texture untouched.
        if self.loupe_is_loading() {
            primary_vp = Some((0, 0, 0, 0));
            compare_vp = None;
        }

        let loupe_bg = ui::theme::colors(&self.egui_ctx).loupe_bg;
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        renderer.set_clear_color(loupe_bg);
        let egui_paint = EguiPaint {
            textures_delta: full_output.textures_delta,
            paint_jobs,
            screen_descriptor,
        };
        let presented = renderer.render(primary_vp, compare_vp, Some(egui_paint));
        // A wgpu validation, out-of-memory or device-lost fault during that
        // frame would have panicked the UI thread without the renderer's error
        // handler (REND-01). Drain the recorded fault instead: drop the image,
        // which can no longer be trusted, so a later photo can recover, and
        // tell the user what happened.
        let gpu_error = renderer.take_error();
        if gpu_error.is_some() {
            renderer.clear_image();
        }
        if let Some(error) = gpu_error {
            let message = match error {
                GpuError::OutOfMemory => crate::i18n::t().gpu_out_of_memory,
                GpuError::Device => crate::i18n::t().gpu_device_error,
            };
            self.set_status(StatusKind::Error, message.into());
        }
        // Retry an unpresentable surface so it draws once revealed. If winit
        // reports it occluded, wait for Occluded(false). macOS sends no
        // Occluded for a window behind another one, and nothing presented
        // means no vsync to pace an immediate retry, so retry on a timer.
        if !presented && !self.occluded {
            if let Some(retry) = Instant::now().checked_add(UNPRESENTED_RETRY) {
                self.repaint_at = Some(self.repaint_at.map_or(retry, |at| at.min(retry)));
            }
        }
    }

    fn apply_ui_actions(&mut self, actions: Vec<ui::UiAction>) {
        // The edit controls are off in a read-only folder; this turns away
        // anything that still gets through, and says why once.
        let mut refused = false;
        for action in actions {
            let marks = action.only_marks();
            if action.edits_folder() && !self.takes(marks) {
                if !std::mem::replace(&mut refused, true) {
                    self.refuse_edit(marks);
                }
                continue;
            }
            match action {
                ui::UiAction::GroupAllBursts => self.group_all_bursts(),
                ui::UiAction::GroupSelectedBursts => self.group_bursts(),
                ui::UiAction::GroupSelected => self.group_selected(),
                ui::UiAction::Undo => self.press_undo(false),
                ui::UiAction::Redo => self.press_undo(true),
                ui::UiAction::RequestDeleteStack => self.request_delete_group(),
                ui::UiAction::CompareStack => self.compare_stack(),
                ui::UiAction::ToggleStack(pos) => self.toggle_stack(pos),
                ui::UiAction::ToggleLabel(label) => self.toggle_label(label),
                ui::UiAction::ScoreAll => self.score_all(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::ImportGpsTracks => self.import_gps_tracks(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::AddGpsTracks(kind) => self.add_gps_tracks(kind),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SetCameraClock { camera, clock } => {
                    self.set_camera_clock(camera, clock)
                }
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::CommitImport => self.commit_import_dialog(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::CancelImport => self.cancel_import_dialog(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::ClearGeotags => self.run_ui(crate::command::Command::ClearGeotags),
                ui::UiAction::ComparePage(page) => self.set_compare_page(page),
                ui::UiAction::SetTileFidelity(f) => self.set_tile_fidelity(f),
                ui::UiAction::PickGroupTile { path, how } => self.pick_group_tile(path, how),
                ui::UiAction::RateGroupMember { path, stars } => {
                    self.rate_group_member(path, stars)
                }
                ui::UiAction::FlagGroupMember { path, flag } => self.flag_group_member(path, flag),
                ui::UiAction::SetCompareCenter(center) => self.set_compare_center(center),
                ui::UiAction::SetMemberAsRep(path) => self.set_member_as_rep(path),
                ui::UiAction::DeleteMember(path) => self.request_delete_member(path),
                ui::UiAction::RequestDeletePicks => self.request_delete_picks(),
                ui::UiAction::Select(pos) => {
                    if pos < self.visible.len() {
                        self.select_single(pos);
                        self.show_sel();
                    }
                }
                ui::UiAction::SelectToggle(pos) => {
                    // The Loupe always shows a photo, so it keeps the last one.
                    let last = self.mode == ViewMode::Loupe && self.selected_cells() == [pos];
                    if pos < self.visible.len() && !last {
                        self.select_toggle(pos);
                        self.show_sel();
                    }
                }
                ui::UiAction::SelectRange(pos) => {
                    if pos < self.visible.len() {
                        self.select_range(pos);
                        self.show_sel();
                    }
                }
                ui::UiAction::QuickCopySettings => self.quick_copy_settings(),
                ui::UiAction::CopySettings => self.copy_settings(),
                ui::UiAction::SavePresetPrompt => self.prompt_save_preset(),
                ui::UiAction::RenamePresetPrompt(id) => self.prompt_rename_preset(id),
                ui::UiAction::SetPresetNameText(text) => self.set_preset_name_text(text),
                ui::UiAction::CommitPresetName => self.commit_preset_name(),
                ui::UiAction::CancelPresetName => self.cancel_preset_name(),
                ui::UiAction::ApplyPreset(preset) => self.apply_preset(&preset),
                ui::UiAction::RequestDeletePreset(id) => {
                    self.pending_confirm = Some(PendingConfirm::DeletePreset(id));
                    self.request_redraw();
                }
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::ImportLrPresets => self.import_lr_presets(),
                ui::UiAction::RescanPresetFolders => {
                    self.rescan_preset_folders(presets::Access::Ask)
                }
                ui::UiAction::AddPresetFolder => self.add_preset_folder_dialog(),
                ui::UiAction::RemovePresetFolder(dir) => self.remove_preset_folder(&dir),
                ui::UiAction::NewCatalog => self.new_catalog_dialog(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::OpenCatalog => self.open_catalog_dialog(),
                ui::UiAction::SwitchCatalog(at) => self.open_catalog(at),
                #[cfg(target_arch = "wasm32")]
                ui::UiAction::SetCatalogNameText(text) => self.set_catalog_name_text(text),
                #[cfg(target_arch = "wasm32")]
                ui::UiAction::CommitCatalogName => self.commit_catalog_name(),
                #[cfg(target_arch = "wasm32")]
                ui::UiAction::CancelCatalogName => self.cancel_catalog_name(),
                ui::UiAction::ToggleHelp => {
                    self.show_help = !self.show_help;
                    self.request_redraw();
                }
                ui::UiAction::ToggleExportForm => self.toggle_export_form(),
                ui::UiAction::SetExportSettings(settings) => self.set_export_settings(settings),
                ui::UiAction::EditExportSettings(settings) => self.edit_export_settings(settings),
                ui::UiAction::RunExport => self.run_export_form(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::ChooseExportFolder => self.choose_export_folder(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SetImmichUrl(url) => self.set_immich_fields(Some(url), None),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SetImmichKey(key) => self.set_immich_fields(None, Some(key)),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::ConnectImmich => self.connect_immich(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::DisconnectImmich => self.disconnect_immich(),
                ui::UiAction::RequestBulk(kind) => self.request_bulk(kind),
                ui::UiAction::ScoreSelection => self.score_selection(),
                ui::UiAction::CancelScoring => self.cancel_scoring(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::IndexAll => self.index_all(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::IndexSelection => self.index_selection(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::Search(text) => self.run_search(&text),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SearchCatalog(text) => self.search_catalog(&text),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::GoToFolder => self.go_to_folder(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::IndexUnindexed => self.index_unindexed(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SetAutoIndex(on) => self.set_auto_index(on),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::AnswerSearchQuestion(yes) => self.answer_search_question(yes),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::GetSearchModel => self.ask_for_search_model(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::SetSearch(on) => self.set_search_on(on),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::CancelIndexing => self.cancel_indexing(),
                ui::UiAction::SetSort(sort) => self.set_sort(sort),
                ui::UiAction::ReverseSort => self.reverse_sort(),
                ui::UiAction::SetZoom(zoom) => self.set_zoom(zoom),
                ui::UiAction::ConfirmPending => self.confirm_pending(),
                ui::UiAction::CancelPending => self.cancel_pending(),
                ui::UiAction::RemoveGroups => self.remove_selected_groups(),
                ui::UiAction::TrashGroups => self.trash_selected_groups(),
                ui::UiAction::OpenLoupe(pos) => {
                    if pos < self.visible.len() {
                        self.select_single(pos);
                        self.enter_loupe();
                    }
                }
                ui::UiAction::SetFilter(f) => self.set_filter(f),
                ui::UiAction::SetFilterCmp(cmp) => self.set_filter_cmp(cmp),
                ui::UiAction::SetRating(stars) => self.set_rating(stars),
                ui::UiAction::SetFlag(flag) => self.set_flag(flag),
                ui::UiAction::SetFlagFilter(f) => self.set_flag_filter(f),
                ui::UiAction::SetLabelFilter(f) => self.set_label_filter(f),
                ui::UiAction::SetCompareFlagFilter(f) => self.set_compare_flag_filter(f),
                ui::UiAction::ScrollFilmstrip(delta) => self.scroll_filmstrip(delta),
                ui::UiAction::ToggleEyesClosed => self.toggle_eyes_filter(),
                ui::UiAction::ToggleSelection => self.toggle_selection(),
                ui::UiAction::ToggleSelectionInvert => self.toggle_selection_invert(),
                ui::UiAction::OpenFolder(p) => {
                    // A click does what Enter does: focus, open, load.
                    self.set_focus(Region::Folders, FocusLevel::Entered);
                    self.open_folder(p);
                }
                ui::UiAction::ToggleFolder(p) => {
                    self.set_focus(Region::Folders, FocusLevel::Entered);
                    self.toggle_folder(p);
                }
                ui::UiAction::RemoveFolder(p) => self.remove_root(&p),
                ui::UiAction::PickFolder => self.open_folder_picker(),
                ui::UiAction::OpenApplePhotos => self.open_apple_photos(),
                ui::UiAction::SetSendFavorites(on) => self.set_send_favorites(on),
                #[cfg(target_arch = "wasm32")]
                ui::UiAction::OpenSamples => self.request_samples(),
                ui::UiAction::EnterGrid => self.enter_grid(),
                ui::UiAction::ToggleFullscreen => self.toggle_fullscreen(),
                ui::UiAction::StartSlideshow => self.start_slideshow(),
                ui::UiAction::SetSlideshowSettings(s) => self.set_slideshow_settings(s),
                ui::UiAction::Focus(region) => {
                    self.focus = region;
                    self.focus_level = FocusLevel::Entered;
                    self.normalize_focus();
                    self.on_focus_changed();
                    self.request_redraw();
                }
                ui::UiAction::FocusToolbar(idx) => {
                    self.set_focus(Region::Toolbar, FocusLevel::Entered);
                    self.toolbar_focus = idx;
                    self.request_redraw();
                }
                ui::UiAction::SetMixerAxis(axis) => self.set_mixer_axis(axis),
                ui::UiAction::ToggleSection(section) => self.toggle_section(section),
                ui::UiAction::SetGradeZone(zone) => self.set_grade_zone(zone),
                ui::UiAction::FocusDevelop(idx) => {
                    self.set_focus(Region::Develop, FocusLevel::Entered);
                    self.develop_focus = idx;
                    self.request_redraw();
                }
                ui::UiAction::SetLanguage(lang) => {
                    crate::i18n::choose(lang);
                    self.update_window_title();
                    self.request_redraw();
                }
                ui::UiAction::SetUpdateCheck(on) => {
                    self.update.set_auto_check(on);
                    self.request_redraw();
                }
                ui::UiAction::OpenDownloads => self.open_downloads(),
                ui::UiAction::OpenFeedback => self.open_feedback(),
                ui::UiAction::SetTheme(theme) => {
                    ui::theme::set(&self.egui_ctx, theme);
                    self.request_redraw();
                }
                #[cfg(target_os = "macos")]
                ui::UiAction::SetAppleToneCurve(on) => self.set_apple_tone_curve(on),
                ui::UiAction::ToggleSettings => {
                    self.show_settings = !self.show_settings;
                    self.request_redraw();
                }
                ui::UiAction::CloseSettings => {
                    self.show_settings = false;
                    self.request_redraw();
                }
                ui::UiAction::StartTour => self.start_tour(),
                ui::UiAction::TourNext => self.tour_next(),
                ui::UiAction::TourBack => self.tour_back(),
                ui::UiAction::EndTour => self.end_tour(),
                ui::UiAction::CropGrab(edge) => self.crop_grab(edge),
                ui::UiAction::CropGrabMove(u, v) => self.crop_grab_move(u, v),
                ui::UiAction::CropDragTo(u, v) => self.crop_drag_to(u, v),
                ui::UiAction::CropRelease => self.crop_release(),
                ui::UiAction::ToggleStraightenTool => self.toggle_straighten_tool(),
                ui::UiAction::StraightenLineFrom(u, v) => self.straighten_line_from(u, v),
                ui::UiAction::StraightenLineTo(u, v) => self.straighten_line_to(u, v),
                ui::UiAction::ResetStraighten => self.reset_straighten(),
                ui::UiAction::ResetCrop => self.reset_crop(),
                ui::UiAction::SetCropAspect(aspect) => self.set_crop_aspect(aspect),
                ui::UiAction::SetCropOverlay(overlay) => self.set_crop_overlay(overlay),
                ui::UiAction::SetCropOrientation(o) => self.set_crop_orientation(o),
                ui::UiAction::Rotate(cw) => self.rotate(cw),
                ui::UiAction::ToggleWbPicker => self.toggle_wb_picker(),
                ui::UiAction::PickWhiteBalance(u, v) => self.pick_white_balance(u, v),
                ui::UiAction::ToggleTouchUp => self.toggle_touchup(),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::Fill(action) => self.fill_action(action),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::Comfy(action) => self.comfy_action(action),
                #[cfg(not(target_arch = "wasm32"))]
                ui::UiAction::Assistant(action) => self.assistant_action(action),
                ui::UiAction::ClickRail(item) => self.click_rail(item),
                ui::UiAction::SetTouchUpRadius(r) => {
                    self.set_touchup_radius(r);
                    self.request_redraw();
                }
                ui::UiAction::SetTouchUpFeather(f) => {
                    self.set_touchup_feather(f);
                    self.request_redraw();
                }
                ui::UiAction::SetTouchUpOpacity(o) => {
                    self.set_touchup_opacity(o);
                    self.request_redraw();
                }
                ui::UiAction::TouchUpClick(u, v) => self.add_touchup(u, v),
                ui::UiAction::SelectTouchUp(i) => {
                    if i < self.current_touchups().len() {
                        self.touchup_selected = Some(i);
                    }
                    self.request_redraw();
                }
                ui::UiAction::DeleteTouchUp => self.delete_selected_touchup(),
                ui::UiAction::ToggleMaskTool(kind) => self.toggle_mask_tool(kind),
                ui::UiAction::DisarmMaskTool => {
                    if self.mask_tool().is_some() {
                        self.tool = LoupeTool::None;
                    }
                    self.request_redraw();
                }
                ui::UiAction::AddMask(m) => {
                    self.add_mask(m);
                }
                ui::UiAction::AddDetectedMask(target) => {
                    self.add_mask(Mask::detected(target));
                }
                ui::UiAction::RetryDetection(i) => self.retry_detection(i),
                ui::UiAction::SetMask(i, m) => self.set_mask(i, m),
                ui::UiAction::SetBrush(b) => self.set_brush(b),
                ui::UiAction::BrushPress(uv, erase) => self.begin_stroke(uv, erase),
                ui::UiAction::BrushDrag(uv) => self.extend_stroke(uv),
                ui::UiAction::BrushRelease(uv) => self.end_stroke(uv),
                ui::UiAction::SelectMask(i) => self.select_mask(i),
                ui::UiAction::DeleteMask(i) => self.delete_mask(i),
                ui::UiAction::SetAdjustments(adj) => self.apply_adjustments(*adj),
                ui::UiAction::SetCopyItems(s) => self.set_copy_items(s),
                ui::UiAction::CommitCopySettings => self.commit_copy_settings(),
                ui::UiAction::CancelCopySettings => self.cancel_copy_settings(),
                ui::UiAction::AutoTone => self.auto_tone_selected(),
                ui::UiAction::ToggleBlackAndWhite => self.toggle_black_and_white(),
                ui::UiAction::SetRemoveCa(on) => self.set_remove_ca(on),
                ui::UiAction::ResetAdjustments => self.reset_adjustments(),
                ui::UiAction::StepSlider(idx, step) => self.step_slider(idx, step),
                ui::UiAction::ResetAllEdits => {
                    let Some(path) = self.shown.path().map(Path::to_path_buf) else {
                        continue;
                    };
                    #[cfg(target_arch = "wasm32")]
                    if !self.current_adjustments().is_identity()
                        || !self.current_touchups().is_empty()
                        || !self.current_masks().is_empty()
                    {
                        crate::web::analytics::property(
                            "develop_edit_applied",
                            "edit_kind",
                            "reset",
                        );
                    }
                    if let Some(spots) = self.touchups.get(&path) {
                        let adj = self.edits.get(&path).copied().unwrap_or_default();
                        self.history.note_touchups(&path, adj, spots);
                    }
                    self.put_masks(&path, Vec::new());
                    self.mask_selected = None;
                    self.put_edit(&path, Adjustments::default());
                    self.touchups.remove(&path);
                    self.folder_store
                        .set_adjustments(&path, &Adjustments::default());
                    self.folder_store.set_touchups(&path, &[]);
                    self.touchup_selected = None;
                    self.push_adjustments();
                    self.hist.invalidate();
                    self.request_redraw();
                }
            }
        }
    }
}

fn digit_of(code: KeyCode) -> Option<u8> {
    use KeyCode::*;
    Some(match code {
        Digit0 | Numpad0 => 0,
        Digit1 | Numpad1 => 1,
        Digit2 | Numpad2 => 2,
        Digit3 | Numpad3 => 3,
        Digit4 | Numpad4 => 4,
        Digit5 | Numpad5 => 5,
        Digit6 | Numpad6 => 6,
        Digit7 | Numpad7 => 7,
        Digit8 | Numpad8 => 8,
        Digit9 | Numpad9 => 9,
        _ => return None,
    })
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Inclusive positions between `anchor` and `pos`, in either order.
fn range_set(anchor: usize, pos: usize) -> BTreeSet<usize> {
    let (lo, hi) = if anchor <= pos {
        (anchor, pos)
    } else {
        (pos, anchor)
    };
    (lo..=hi).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[usize]) -> BTreeSet<usize> {
        items.iter().copied().collect()
    }

    #[test]
    fn range_set_is_inclusive_and_order_agnostic() {
        assert_eq!(range_set(2, 5), set(&[2, 3, 4, 5]));
        assert_eq!(range_set(5, 2), set(&[2, 3, 4, 5])); // same range, anchor after
        assert_eq!(range_set(3, 3), set(&[3])); // single cell
    }

    /// In a narrow window the grid toolbar's tail (the Actions menu) scrolls
    /// off, but a horizontal scroll over the row brings it back, instead of it
    /// being clipped away unreachably (UI-B-02).
    #[test]
    fn a_narrow_grid_toolbar_scrolls_to_reach_the_actions_menu() {
        use crate::app::test_support::{folder_app, settled_at};
        let (mut app, dir, _paths) = folder_app("toolbar-overflow", 3);
        let t = crate::i18n::t();
        let actions = format!("{} \u{23f7}", t.actions_menu);
        let window = egui::Vec2::new(700.0, 800.0);
        let _ = settled_at(&mut app, window);
        let before = settled_at(&mut app, window);
        assert!(
            !before.has(&actions),
            "the Actions menu should start scrolled off a 700pt window"
        );
        // Horizontal scroll over the toolbar row reveals its right end.
        let row = before.pos_of(t.rating_filter);
        let ctx = app.egui_ctx.clone();
        let scroll = |app: &mut App| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, window)),
                events: vec![
                    egui::Event::PointerMoved(row),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(-4000.0, 0.0),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                let _ = crate::ui::draw(ui, app);
            });
        };
        scroll(&mut app);
        scroll(&mut app);
        let after = settled_at(&mut app, window);
        assert!(
            after.has(&actions),
            "a horizontal scroll should bring the Actions menu into reach"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What was read from a folder's files is read again on the next visit,
    /// so an edit made outside the app in between shows.
    #[test]
    fn leaving_a_folder_forgets_what_was_read_from_its_files() {
        use crate::app::test_support::{folder_app, temp_folder};
        let (mut app, dir, paths) = folder_app("leave-folder-caches", 2);
        let photo = paths[0].clone();
        app.exif_cache.insert(photo.clone(), Default::default());
        app.capture_times.insert(photo.clone(), None);
        app.sort_meta.insert(photo.clone(), Default::default());

        let other = temp_folder("leave-folder-caches-other");
        app.load_folder(other.clone());
        assert!(!app.exif_cache.contains_key(&photo), "exif_cache");
        assert!(!app.capture_times.contains_key(&photo), "capture_times");
        assert!(!app.sort_meta.contains_key(&photo), "sort_meta");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    /// Opening a file in another folder must drop the leaving folder's undo
    /// history and Touch Up stacks. Camera folders reuse file names, so a
    /// leaked group step would otherwise be written into the new folder.
    #[test]
    fn opening_a_file_in_another_folder_drops_the_old_undo_history() {
        use crate::app::test_support::{folder_app, temp_folder};
        let (mut app, dir_a, paths_a) = folder_app("open-file-leaks-undo", 2);
        app.selected = set(&[0, 1]);
        app.sel = Some(0);
        app.group_selected();
        assert!(app.history.can_undo(), "a group step is on the undo stack");
        // A Touch Up stack for a name both folders share.
        app.touchup_undo
            .insert(paths_a[0].clone(), vec![fill::TouchStep::Spots(Vec::new())]);

        // Folder B reuses folder A's file names, as camera folders do.
        let dir_b = temp_folder("open-file-leaks-undo-b");
        let file_b = dir_b.join("0.jpg");
        std::fs::write(&file_b, []).unwrap();
        std::fs::write(dir_b.join("1.jpg"), []).unwrap();

        app.open(file_b);
        assert!(
            !app.history.can_undo(),
            "the leaving folder's undo history is gone"
        );
        assert!(app.touchup_undo.is_empty(), "Touch Up stacks are gone");
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}
