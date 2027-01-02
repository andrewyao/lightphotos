// SPDX-License-Identifier: MIT OR Apache-2.0

//! The egui chrome: Grid, filmstrip, toolbar, panels, and overlays. The wgpu
//! renderer draws the loupe image; this module draws everything around it and
//! returns the loupe rect plus the user's actions for `main.rs` to apply. The
//! Loupe's central panel is transparent so the wgpu image shows through.

use crate::app::{App, CropEdge, FlagCoverage, FocusLevel, Region, ShownTier, ViewMode};
use crate::develop::Adjustments;
use crate::i18n::{t, Lang};
use crate::navigation::Cmp;
use crate::sidecar::Flag;

/// An action the UI wants `App` to perform after the frame is built. Positions
/// are indices into the *visible* list (same space as `App::sel`).
#[derive(Debug, PartialEq)]
pub enum UiAction {
    Select(usize),
    /// Group the bursts among every photo in the grid. Native only.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "a native-only action")
    )]
    GroupAllBursts,
    /// Group the bursts among the selected photos.
    GroupSelectedBursts,
    /// Stack the selected photos into one.
    GroupSelected,
    /// The header's Undo and Redo buttons.
    Undo,
    Redo,
    /// Ask to trash every photo in the selected stacks.
    RequestDeleteStack,
    /// Open the stack under the cursor in the Compare pane.
    CompareStack,
    /// Expand or collapse the stack whose badge this cell carries.
    ToggleStack(usize),
    /// Give the selection this color label, or clear it when every photo
    /// has it already.
    ToggleLabel(crate::sidecar::ColorLabel),
    /// Score every photo in the grid, group members included.
    ScoreAll,
    /// "Import GPS Tracks…": pick GPX files or folders, then the dialog.
    #[cfg(not(target_arch = "wasm32"))]
    ImportGpsTracks,
    /// The import dialog's own picker.
    #[cfg(not(target_arch = "wasm32"))]
    AddGpsTracks(crate::app::PickKind),
    /// A camera row's clock, as chosen.
    #[cfg(not(target_arch = "wasm32"))]
    SetCameraClock {
        camera: crate::app::CameraKey,
        clock: crate::app::CameraClock,
    },
    #[cfg(not(target_arch = "wasm32"))]
    CommitImport,
    #[cfg(not(target_arch = "wasm32"))]
    CancelImport,
    /// Forget the folder's GPX locations.
    #[cfg(not(target_arch = "wasm32"))]
    ClearGeotags,
    /// Show this page of the group's tiles.
    ComparePage(usize),
    /// Native only, as is the row that sends it.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "a native-only action")
    )]
    SetTileFidelity(crate::app::TileFidelity),
    /// A click on this member's tile in the Compare pane, which changes the
    /// picks as `how` says. The representative is never picked.
    PickGroupTile {
        path: std::path::PathBuf,
        how: crate::app::PickHow,
    },
    /// Stars on a member's tile in the Compare pane (0 clears).
    RateGroupMember {
        path: std::path::PathBuf,
        stars: u8,
    },
    /// A flag on a member's tile in the Compare pane (`None` clears).
    FlagGroupMember {
        path: std::path::PathBuf,
        flag: Option<crate::sidecar::Flag>,
    },
    /// Move Compare's focus square to center on this point of the photo.
    SetCompareCenter(egui::Pos2),
    /// Make this member of the shown group its representative.
    SetMemberAsRep(std::path::PathBuf),
    /// Ask to trash this member of the shown group, from its tile.
    DeleteMember(std::path::PathBuf),
    /// Ask to confirm trashing the picked members.
    RequestDeletePicks,
    /// Cmd-click: toggle this cell in the multi-selection.
    SelectToggle(usize),
    /// Shift-click: extend the range selection to this cell.
    SelectRange(usize),
    OpenLoupe(usize),
    /// Copy the primary photo's remembered Copy Settings items to the
    /// in-app clipboard, with no dialog.
    QuickCopySettings,
    /// Open Copy Settings for the primary photo.
    CopySettings,
    /// Open the name prompt for a new preset, seeded with a suggestion.
    SavePresetPrompt,
    /// Open the name prompt on an existing preset.
    RenamePresetPrompt(u64),
    /// The name prompt's field changed.
    SetPresetNameText(String),
    CommitPresetName,
    CancelPresetName,
    /// Apply this preset to the photos the keyboard acts on.
    ApplyPreset(PresetRef),
    /// Ask to delete this preset (opens its own confirm modal).
    RequestDeletePreset(u64),
    /// Open the Lightroom preset picker. Native only; the browser has no
    /// multi-file picker wired up yet.
    #[cfg(not(target_arch = "wasm32"))]
    ImportLrPresets,
    /// A click that may ask the browser for withheld access: read the
    /// preset folders again.
    RescanPresetFolders,
    /// Pick a folder of Lightroom presets to list on the Presets page.
    AddPresetFolder,
    /// Stop listing this preset folder's presets.
    RemovePresetFolder(std::path::PathBuf),
    /// New Catalog…: the save dialog, or on the web the name prompt, then a
    /// switch to the new catalog.
    NewCatalog,
    /// Open Catalog…: the folder picker, then a switch.
    #[cfg(not(target_arch = "wasm32"))]
    OpenCatalog,
    /// Switch to this catalog from the Folders heading's list.
    SwitchCatalog(crate::persist::catalog::CatalogRef),
    /// A keystroke in New Catalog's name prompt, and its two ways out.
    #[cfg(target_arch = "wasm32")]
    SetCatalogNameText(String),
    #[cfg(target_arch = "wasm32")]
    CommitCatalogName,
    #[cfg(target_arch = "wasm32")]
    CancelCatalogName,
    ToggleHelp,
    /// Open the export form, or close it if it is showing.
    ToggleExportForm,
    SetExportSettings(crate::export::ExportSettings),
    /// A keystroke in an export text field: kept, saved when it loses focus.
    EditExportSettings(crate::export::ExportSettings),
    /// Export the selection with the form's settings.
    RunExport,
    #[cfg(not(target_arch = "wasm32"))]
    ChooseExportFolder,
    #[cfg(not(target_arch = "wasm32"))]
    SetImmichUrl(String),
    #[cfg(not(target_arch = "wasm32"))]
    SetImmichKey(String),
    #[cfg(not(target_arch = "wasm32"))]
    ConnectImmich,
    #[cfg(not(target_arch = "wasm32"))]
    DisconnectImmich,
    /// Ask to run a bulk action on the current selection (opens a confirm modal).
    RequestBulk(BulkKind),
    /// Score the selection's quality. Read-only on the photos, so no confirm.
    ScoreSelection,
    CancelScoring,
    /// Index every photo the Grid shows for search.
    #[cfg(not(target_arch = "wasm32"))]
    IndexAll,
    /// Index the selection for search. The first run asks to download the
    /// model.
    #[cfg(not(target_arch = "wasm32"))]
    IndexSelection,
    /// Search the open folder for what this says; empty ends the search.
    #[cfg(not(target_arch = "wasm32"))]
    Search(String),
    #[cfg(not(target_arch = "wasm32"))]
    /// Search the whole catalog, on a page of its own; empty leaves it.
    SearchCatalog(String),
    /// Open the folder of the search's photo that is selected.
    #[cfg(not(target_arch = "wasm32"))]
    GoToFolder,
    /// Index the photos the search shown could not look at.
    #[cfg(not(target_arch = "wasm32"))]
    IndexUnindexed,
    /// Ask to download the search model.
    #[cfg(not(target_arch = "wasm32"))]
    GetSearchModel,
    /// Settings: have Search at all.
    #[cfg(not(target_arch = "wasm32"))]
    SetSearch(bool),
    /// Settings: index the whole catalog without being asked.
    #[cfg(not(target_arch = "wasm32"))]
    SetAutoIndex(bool),
    /// The answer to the question about Search on screen.
    #[cfg(not(target_arch = "wasm32"))]
    AnswerSearchQuestion(bool),
    /// Stop indexing, or the model download.
    #[cfg(not(target_arch = "wasm32"))]
    CancelIndexing,
    SetSort(crate::app::GridSort),
    ReverseSort,
    /// Zoom the Loupe to this many screen pixels per source pixel, about
    /// the center.
    SetZoom(f32),
    /// Run the action the open confirm dialog asks about.
    ConfirmPending,
    CancelPending,
    RemoveGroups,
    TrashGroups,
    /// `None` clears the star filter.
    SetFilter(Option<(Cmp, u8)>),
    /// Change the toolbar comparator applied to star-level clicks (≥ / = / ≤).
    SetFilterCmp(Cmp),
    /// Rate the current selection/shown image (0 clears).
    SetRating(u8),
    /// Flag the selected photo (`None` clears).
    SetFlag(Option<crate::sidecar::Flag>),
    /// The grid's flag filter.
    SetFlagFilter(crate::navigation::FlagSet),
    /// The grid's color label filter. Empty shows all.
    SetLabelFilter(Vec<crate::sidecar::ColorLabel>),
    /// The Compare pane's flag filter.
    SetCompareFlagFilter(crate::navigation::FlagFilter),
    /// Raw per-frame wheel delta over the filmstrip (egui: positive is up or
    /// left). `App` accumulates it across frames into whole photo steps.
    ScrollFilmstrip(f32),
    /// Show only photos where the face pass found a blink. Covers only photos
    /// the face pass has reached so far.
    ToggleEyesClosed,
    /// Subject-selection overlay. The mask is computed the first time it turns on.
    ToggleSelection,
    ToggleSelectionInvert,
    /// Load this folder's images, opening it in the tree if it is closed.
    OpenFolder(std::path::PathBuf),
    /// Open or close this folder in the tree without loading it.
    ToggleFolder(std::path::PathBuf),
    /// Drop this root from the Folders list. Its files stay as they are.
    RemoveFolder(std::path::PathBuf),
    /// Open the folder picker (`App::open_folder_picker`).
    PickFolder,
    /// Show the Apple Photos library (`App::open_apple_photos`).
    OpenApplePhotos,
    /// Whether Send to Apple Photos makes the Picks favorites.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "apple-photos")),
        allow(dead_code, reason = "only that build has the dialog")
    )]
    SetSendFavorites(bool),
    #[cfg(target_arch = "wasm32")]
    OpenSamples,
    /// Leave the Loupe for the Grid, as the G key does.
    EnterGrid,
    /// Show only the Loupe's photo, full screen, or leave that, as F does.
    ToggleFullscreen,
    /// Show the Grid's photos full screen one after another.
    StartSlideshow,
    SetSlideshowSettings(crate::app::SlideshowSettings),
    CropGrab(CropEdge),
    /// Begin moving the whole crop rectangle, anchored at this texture coordinate.
    CropGrabMove(f32, f32),
    /// Move the active crop drag to this normalized texture coordinate.
    CropDragTo(f32, f32),
    CropRelease,
    ToggleStraightenTool,
    /// Start the Straighten tool's line at this canvas coordinate.
    StraightenLineFrom(f32, f32),
    StraightenLineTo(f32, f32),
    ResetStraighten,
    /// Put the crop draft back to the full, level frame.
    ResetCrop,
    SetCropAspect(crate::app::CropAspect),
    SetCropOverlay(crate::app::CropOverlay),
    SetCropOrientation(crate::app::CropOrientation),
    /// Rotate the shown photo 90 degrees, clockwise if true.
    Rotate(bool),
    /// While armed, the next Loupe click samples a pixel and solves temp and
    /// tint to make it neutral gray.
    ToggleWbPicker,
    /// The WB picker's armed click landed at this normalized texture coordinate.
    PickWhiteBalance(f32, f32),
    /// A rail icon: turns its page off when it is the one lit, otherwise
    /// shows it.
    ClickRail(crate::app::RailItem),
    ToggleTouchUp,
    SetTouchUpRadius(f32),
    SetTouchUpFeather(f32),
    SetTouchUpOpacity(f32),
    TouchUpClick(f32, f32),
    SelectTouchUp(usize),
    DeleteTouchUp,
    /// Touch Up's Generative brush and the fills it makes.
    #[cfg(not(target_arch = "wasm32"))]
    Fill(FillAction),
    /// Settings ▸ ComfyUI.
    #[cfg(not(target_arch = "wasm32"))]
    Comfy(ComfyAction),
    #[cfg(not(target_arch = "wasm32"))]
    Assistant(AssistantAction),
    /// Arms the mask tool for a shape, or puts it down if it is armed.
    ToggleMaskTool(crate::app::MaskKind),
    /// Puts the mask tool down, as a finished draw does.
    DisarmMaskTool,
    /// A drawn mask: added to the shown photo and selected.
    AddMask(crate::develop::Mask),
    /// A Subject or Sky mask: added, selected, and its detection queued.
    AddDetectedMask(crate::develop::DetectTarget),
    /// Runs mask `.0`'s detection again after a failure or an empty result.
    RetryDetection(usize),
    /// Mask `.0` of the shown photo becomes `.1`.
    SetMask(usize, crate::develop::Mask),
    /// The mask Brush's size, feather, flow and Erase.
    SetBrush(crate::app::BrushSettings),
    /// A press on the photo with the Brush armed, at source UV `.0`, with
    /// Alt held for `.1`: a stroke starts.
    BrushPress([f32; 2], bool),
    /// The pointer moved to source UV `.0` while painting.
    BrushDrag([f32; 2]),
    /// The pointer let go, at source UV `.0` when it is over the photo.
    BrushRelease(Option<[f32; 2]>),
    SelectMask(Option<usize>),
    DeleteMask(usize),
    SetAdjustments(Box<Adjustments>),
    /// The items ticked in the open Copy Settings.
    SetCopyItems(crate::develop::copy::CopyItems),
    CommitCopySettings,
    CancelCopySettings,
    /// Tick or clear Remove Chromatic Aberration for the loupe photo.
    SetRemoveCa(bool),
    /// The Sliders tab's Reset: tone, color, detail and curve back to
    /// default. Crop, straighten and touch-ups belong to other tabs and stay.
    ResetAdjustments,
    /// A step button of slider `.0` while several photos are selected.
    StepSlider(usize, crate::app::SliderStep),
    /// The photo menu's Reset: the shown photo's whole edit, touch-ups too.
    ResetAllEdits,
    /// Pick develop settings for each selected photo from its own histogram.
    AutoTone,
    /// Turn the selection black and white, or back to color.
    ToggleBlackAndWhite,
    Focus(Region),
    /// Focus the Toolbar with the keyboard cursor on this control index.
    FocusToolbar(usize),
    /// Focus the Develop panel with the keyboard cursor on this slider index.
    FocusDevelop(usize),
    /// Show the Color Mixer's hue, saturation or luminance sliders.
    SetMixerAxis(crate::develop::ColorAxis),
    /// Fold a Sliders page section shut, or open it again.
    ToggleSection(crate::develop::Section),
    /// Show the sliders of this Color Grading wheel.
    SetGradeZone(crate::develop::Zone),
    SetLanguage(Lang),
    SetTheme(theme::Theme),
    /// Turn the once-a-day check for a newer version on or off.
    SetUpdateCheck(bool),
    /// Open the downloads page in the browser.
    OpenDownloads,
    OpenFeedback,
    /// Render RAWs with Apple's tone curve, or with our own base curve.
    #[cfg(target_os = "macos")]
    SetAppleToneCurve(bool),
    /// Open the Settings dialog, or close it if it is showing.
    ToggleSettings,
    CloseSettings,
    /// Start the guided tour from its first stop.
    StartTour,
    /// The tour's next stop; past the last one, the tour ends.
    TourNext,
    TourBack,
    /// Skip or finish the tour.
    EndTour,
}

/// A preset by where it lives: the library by id, or a preset folder by
/// file. A folder preset is looked up in the last scan, never read again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetRef {
    Library(u64),
    Folder(std::path::PathBuf),
}

/// A bulk action requested from the toolbar, run against the current
/// multi-selection after confirmation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BulkKind {
    /// Apply the copied develop settings.
    ApplySettings,
    AutoTone,
    /// Auto Tone every photo in the grid, not the selection.
    AutoToneAll,
    /// Move to the Trash.
    Delete,
    /// Give Apple Photos the edited versions (`app/photos_send.rs`).
    SendToPhotos,
}

/// What the Generative brush's controls ask for. Not in the browser, which
/// draws fills and can't make them.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
pub enum FillAction {
    /// `+ Brush` lit under Touch Up.
    SetOn(bool),
    SetPrompt(String),
    /// A press on the photo at source UV: a stroke starts.
    Press([f32; 2]),
    Drag([f32; 2]),
    /// The pointer let go, at source UV when it is over the photo: the
    /// stroke is sent.
    Release(Option<[f32; 2]>),
    /// Sends the kept stroke again.
    Generate,
    /// New variants for the picked fill.
    GenerateMore,
    /// Stops the running generation.
    Cancel,
    /// Drops the kept stroke.
    Discard,
    Select(usize),
    /// The picked fill's next variant, or the one before.
    Cycle {
        forward: bool,
    },
    Delete,
}

/// What the Assistant panel and its Settings row ask for.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
pub enum AssistantAction {
    SetEnabled(bool),
    /// The header button.
    Toggle,
    /// Look for OpenCode again.
    Retry,
    GetOpenCode,
    EditDraft(String),
    Send,
    Stop,
    NewChat,
    SetModel(String),
    /// Allow (true) or refuse the command that waits for the user.
    Answer(bool),
}

/// What Settings ▸ ComfyUI asks for. A model is named by its file.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
pub enum ComfyAction {
    SetEnabled(bool),
    /// The Server field's text changed.
    EditServer(String),
    /// The Server field lost focus.
    CommitServer,
    ChooseModelsFolder,
    SetFeature(&'static str, bool),
    Download(&'static str),
    CancelDownload(&'static str),
}

impl UiAction {
    /// Whether an action that [`edits_folder`](Self::edits_folder) changes
    /// only stars, flags or labels, which a search's photos take too, or
    /// steps the history, which there holds only those.
    pub(crate) fn only_marks(&self) -> bool {
        use UiAction::*;
        matches!(
            self,
            Undo | Redo
                | ToggleLabel(_)
                | SetRating(_)
                | SetFlag(_)
                | RateGroupMember { .. }
                | FlagGroupMember { .. }
        )
    }

    /// Whether the action edits the open folder's photos, so a read-only
    /// folder turns it away. Its control is off there too; this is the gate
    /// behind it.
    pub(crate) fn edits_folder(&self) -> bool {
        use UiAction::*;
        matches!(
            self,
            GroupAllBursts
                | GroupSelectedBursts
                | GroupSelected
                | Undo
                | Redo
                | RequestDeleteStack
                | ToggleLabel(_)
                | ScoreAll
                | RateGroupMember { .. }
                | FlagGroupMember { .. }
                | SetMemberAsRep(_)
                | DeleteMember(_)
                | RequestDeletePicks
                | ApplyPreset(_)
                | RequestBulk(_)
                | ScoreSelection
                | RemoveGroups
                | TrashGroups
                | SetRating(_)
                | SetFlag(_)
                | CropGrab(_)
                | CropGrabMove(..)
                | CropDragTo(..)
                | CropRelease
                | ToggleStraightenTool
                | StraightenLineFrom(..)
                | StraightenLineTo(..)
                | ResetStraighten
                | ResetCrop
                | SetCropAspect(_)
                | SetCropOrientation(_)
                | Rotate(_)
                | ToggleWbPicker
                | PickWhiteBalance(..)
                | ToggleTouchUp
                | TouchUpClick(..)
                | DeleteTouchUp
                | ToggleMaskTool(_)
                | AddMask(_)
                | AddDetectedMask(_)
                | RetryDetection(_)
                | SetMask(..)
                | BrushPress(..)
                | BrushDrag(_)
                | BrushRelease(_)
                | DeleteMask(_)
                | SetAdjustments(_)
                | SetRemoveCa(_)
                | ResetAdjustments
                | StepSlider(..)
                | ResetAllEdits
                | AutoTone
                | ToggleBlackAndWhite
        )
    }
}

/// Lay out `add` with its controls off while the open folder is read-only,
/// the way the app disables any control that can't act now. The line
/// under the folder's name says why.
pub(super) fn editable<R>(ui: &mut egui::Ui, app: &App, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.add_enabled_ui(!app.read_only(), add).inner
}

/// [`editable`] for the stars, flags and labels, which a search's photos
/// take though they take no other edit.
pub(super) fn markable<R>(ui: &mut egui::Ui, app: &App, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.add_enabled_ui(app.can_mark(), add).inner
}

/// What `draw` returns to `main.rs` each frame.
#[derive(Default)]
pub struct FrameOutput {
    /// The central rect (logical px) left for the loupe image, in Loupe mode.
    pub loupe_rect: Option<egui::Rect>,
    /// Actions to apply this frame.
    pub actions: Vec<UiAction>,
}

#[cfg(not(target_arch = "wasm32"))]
mod assistant;
mod develop_panel;
mod export_panel;
pub mod font_size;
mod form;
mod grade_wheel;
mod grid;
mod home;
mod info_panel;
mod loupe;
mod mask_overlay;
mod modals;
mod photo_menu;
mod presets;
#[cfg(not(target_arch = "wasm32"))]
mod search;
mod tabs;
pub mod theme;
/// `pub(crate)` so `app::nav` can walk `ToolbarControl`, the list the toolbar
/// row is drawn from.
pub(crate) mod toolbar;
pub(crate) mod tour;

#[cfg(test)]
pub(crate) use develop_panel::rail_button_rect;
use develop_panel::{draw_develop_panel, draw_develop_rail};
use export_panel::draw_export_panel;
pub(crate) use form::Role;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use grid::grid_offset;
use grid::{draw_grid, draw_left_panel};
use info_panel::draw_info_panel;
use loupe::draw_loupe;
pub(crate) use modals::delete_group_tab_order;
use modals::{
    confirm_modal, copy_settings_modal, delete_group_modal, delete_preset_modal, help_modal,
    preset_name_modal, settings_modal,
};
use toolbar::{grid_toolbar, selection_bar};

/// Build the egui UI for one frame.
pub fn draw(ui: &mut egui::Ui, app: &mut App) -> FrameOutput {
    let mut out = FrameOutput::default();
    app.clear_cell_rects();
    app.show_launch_notice();
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.assistant.left_edge = None;
    }

    // Full screen, the Loupe draws only the photo, its toasts and dialogs.
    if app.fullscreen_shown() {
        draw_loupe(ui, app, &mut out);
        slide_fade(ui, app);
        status_toast(ui, app);
        dialogs(ui, app, &mut out);
        return out;
    }

    // Drawn first and on every screen, so the Open button never moves.
    app_header(ui, app, &mut out);
    app.prime_visible_subdirs();

    // Everything below assumes a folder is open.
    if !app.has_playlist() {
        home::draw_home(ui, app, &mut out);
        tour::draw(ui, app, &mut out);
        return out;
    }

    let mode = app.mode();

    // egui panels claim space in call order. Drawing the side panels before
    // the toolbar gives them full window height and keeps the toolbar in the
    // middle column.
    if app.left_panel_visible() {
        draw_left_panel(ui, app, &mut out);
    }
    // Presets, Info, Develop and Export are pages of one right-hand panel,
    // inside the rail that switches between them.
    // The Assistant sits outside the rail, so a page and the chat show at once.
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.open() {
        assistant::draw_assistant_panel(ui, app, &mut out);
    }
    draw_develop_rail(ui, app, true, &mut out);
    if app.export_form_open() {
        draw_export_panel(ui, app, mode == ViewMode::Loupe, &mut out);
    } else if app.info_open() {
        draw_info_panel(ui, app, mode == ViewMode::Loupe);
    } else if app.presets_page_open() {
        presets::draw_presets_panel(ui, app, &mut out);
    } else if app.develop_page_shown().is_some() {
        draw_develop_panel(ui, app, &mut out);
    }

    // The Loupe has no toolbar. Changing the filter while a photo is open
    // could drop that photo out of the Grid's selection and break rating it.
    // Its actions on the photo sit in its info bar instead.
    folder_title_bar(ui, app, &mut out);
    if mode != ViewMode::Loupe {
        grid_toolbar(ui, app, &mut out);
        selection_bar(ui, app, &mut out);
    }
    match mode {
        ViewMode::Grid => draw_grid(ui, app, &mut out),
        ViewMode::Loupe => draw_loupe(ui, app, &mut out),
    }
    status_toast(ui, app);
    dialogs(ui, app, &mut out);
    tour::draw(ui, app, &mut out);
    out
}

/// The dialogs, each drawn only while it is open.
fn dialogs(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    confirm_modal(ui, app, out);
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    modals::send_to_photos_modal(ui, app, out);
    delete_group_modal(ui, app, out);
    delete_preset_modal(ui, app, out);
    preset_name_modal(ui, app, out);
    #[cfg(not(target_arch = "wasm32"))]
    modals::gps_import_modal(ui, app, out);
    #[cfg(target_arch = "wasm32")]
    modals::catalog_name_modal(ui, app, out);
    help_modal(ui, app, out);
    settings_modal(ui, app, out);
    copy_settings_modal(ui, app, out);
    #[cfg(not(target_arch = "wasm32"))]
    modals::search_question_modal(ui, app, out);
}

/// The "LightPhotos" wordmark, the catalog picker, Undo, Redo and the field
/// that searches the catalog at the left; Feedback, help, Tour and Settings at
/// the right, on every screen. The wordmark copies the lightphotos.app site's
/// `.lp-wordmark` style: "Light" in the default text color, "Photos" in
/// italic brand blue. The web canvas fills the viewport, so the site's HTML
/// header can't wrap it; native draws the same header.
fn app_header(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let panel = egui::Panel::top("lp_app_header")
        .frame(egui::Frame::side_top_panel(ui.style()).fill(theme::colors(ui.ctx()).header))
        .show_inside(ui, |ui| {
            toolbar::toolbar_spacing(ui);
            ui.add_space(font_size::px(ui.style(), 4.0));
            ui.horizontal(|ui| {
                // One height for the catalog picker, Undo, Redo and the
                // buttons at the right, whatever each one holds.
                let font = egui::TextStyle::Button.resolve(ui.style());
                let text_h = ui.fonts_mut(|f| f.row_height(&font));
                let height = ui
                    .spacing()
                    .interact_size
                    .y
                    .max(text_h + 2.0 * ui.spacing().button_padding.y);
                ui.spacing_mut().interact_size.y = height;
                ui.add_space(font_size::px(ui.style(), 8.0));
                let font_id = egui::TextStyle::Heading.resolve(ui.style());
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    "Light",
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        // egui paints PLACEHOLDER glyphs in the widget's normal
                        // text color.
                        color: egui::Color32::PLACEHOLDER,
                        ..Default::default()
                    },
                );
                job.append(
                    "Photos",
                    0.0,
                    egui::TextFormat {
                        font_id,
                        color: theme::BRAND_BLUE,
                        italics: true,
                        ..Default::default()
                    },
                );
                ui.label(job);
                ui.add_space(font_size::px(ui.style(), 8.0));
                catalog_picker(ui, app, out);
                ui.add_space(font_size::px(ui.style(), 8.0));
                undo_redo_buttons(ui, app, out);

                // Not in the F6 focus cycle; `?` and `Cmd+,` are their keyboard
                // routes. Open Folder lives in the Folders panel.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(font_size::px(ui.style(), 8.0));
                    if ui
                        .button(t().settings)
                        .on_hover_text(crate::i18n::keys(t().settings_tip))
                        .clicked()
                    {
                        out.actions.push(UiAction::ToggleSettings);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if app.assistant.enabled() {
                        let button = egui::Button::selectable(app.assistant.open(), t().assistant);
                        if ui
                            .add_enabled(app.has_playlist(), button)
                            .on_hover_text(t().assistant_tip)
                            .clicked()
                        {
                            out.actions
                                .push(UiAction::Assistant(AssistantAction::Toggle));
                        }
                    }
                    if ui.button(t().tour).on_hover_text(t().tour_tip).clicked() {
                        out.actions.push(UiAction::StartTour);
                    }
                    if ui.button("?").on_hover_text(t().help_tip).clicked() {
                        out.actions.push(UiAction::ToggleHelp);
                    }
                    if ui
                        .button(t().feedback)
                        .on_hover_text(t().feedback_tip)
                        .clicked()
                    {
                        out.actions.push(UiAction::OpenFeedback);
                    }
                    if let Some(newer) = app.update_available() {
                        if update_link(ui, t().update_available)
                            .on_hover_text(t().update_tip.replace("{version}", &newer.to_string()))
                            .clicked()
                        {
                            out.actions.push(UiAction::OpenDownloads);
                        }
                    }
                    // Last, in the room the buttons on both sides leave.
                    #[cfg(not(target_arch = "wasm32"))]
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(font_size::px(ui.style(), 8.0));
                        search::catalog_field(ui, app, out);
                    });
                });
            });
            ui.add_space(font_size::px(ui.style(), 4.0));
        });
    tour::anchor(ui.ctx(), tour::TourStep::Header, panel.response.rect);
}

/// The update cue: a small red pill, the way a notification badge reads, so a
/// new version is noticed without a dialog or a toast. It takes the danger
/// fill, which every theme's contrast test already holds.
pub(super) fn update_link(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let colors = theme::colors(ui.ctx());
    let label = egui::RichText::new(text).color(colors.danger_text);
    ui.add(
        egui::Button::new(label)
            .fill(colors.danger_fill)
            .corner_radius(egui::CornerRadius::same(u8::MAX)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The catalog picker's text: the catalog's name with a dropdown mark.
pub(crate) fn catalog_picker_label(name: &str) -> String {
    format!("{name} \u{25BE}")
}

/// The catalog's name after the wordmark, as a dropdown that makes a
/// catalog, natively opens one, and switches to a recent one, or on the web
/// to any catalog in this browser.
fn catalog_picker(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    ui.menu_button(catalog_picker_label(app.catalog_name()), |ui| {
        if ui.button(t().new_catalog).clicked() {
            out.actions.push(UiAction::NewCatalog);
            ui.close();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if ui.button(t().open_catalog).clicked() {
            out.actions.push(UiAction::OpenCatalog);
            ui.close();
        }
        let recent = app.recent_catalogs();
        if !recent.is_empty() {
            ui.separator();
        }
        for at in recent {
            let open = app.is_open_catalog(at);
            if ui.selectable_label(open, at.name()).clicked() {
                if !open {
                    out.actions.push(UiAction::SwitchCatalog(at.clone()));
                }
                ui.close();
            }
        }
    })
    .response
    .on_hover_text(t().catalog_tip);
}

/// Undo and Redo, big and beside the catalog picker so a slip is one click
/// from being taken back. Off when there is nothing to take back or put back.
fn undo_redo_buttons(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let size = egui::vec2(
        font_size::px(ui.style(), 44.0),
        ui.spacing().interact_size.y,
    );
    let (undo, redo) = (t().menu.undo, t().menu.redo);
    let buttons = [
        (
            false,
            app.undo_available(),
            undo,
            format!("{undo} ({})", crate::i18n::keys("Cmd+Z")),
            UiAction::Undo,
        ),
        (
            true,
            app.redo_available(),
            redo,
            format!("{redo} ({})", crate::i18n::keys("Cmd+Shift+Z")),
            UiAction::Redo,
        ),
    ];
    for (mirror, enabled, label, tip, action) in buttons {
        let clicked = ui
            .add_enabled_ui(enabled, |ui| {
                let response = ui.add(egui::Button::new("").min_size(size));
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label)
                });
                let color = ui.style().interact(&response).fg_stroke.color;
                paint_undo_arrow(
                    ui.painter(),
                    response.rect.center(),
                    font_size::px(ui.style(), 1.3),
                    mirror,
                    color,
                );
                response.on_hover_text(tip).clicked()
            })
            .inner;
        if clicked {
            out.actions.push(action);
        }
    }
}

/// A curved arrow centred on `c`, `u` points to a unit: an arc over the top
/// that ends in a head pointing down on the left (Undo), or on the right
/// when `mirror` is set (Redo). Strokes only, so it needs no font coverage.
fn paint_undo_arrow(
    painter: &egui::Painter,
    c: egui::Pos2,
    u: f32,
    mirror: bool,
    color: egui::Color32,
) {
    let sign = if mirror { -1.0 } else { 1.0 };
    let p = |x: f32, y: f32| egui::pos2(c.x + sign * x * u, c.y + (y + 3.0) * u);
    let stroke = egui::Stroke::new(1.9 * u, color);
    let radius = 8.0;
    let steps = 24;
    let start = -20.0_f32.to_radians();
    let end = -160.0_f32.to_radians();
    let arc: Vec<egui::Pos2> = (0..=steps)
        .map(|i| {
            let a = start + (end - start) * i as f32 / steps as f32;
            p(radius * a.cos(), radius * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(arc, stroke));
    let (tip_x, tip_y) = (radius * end.cos(), radius * end.sin());
    let (dx, dy) = (end.sin(), -end.cos());
    let at = |along: f32, across: f32| {
        p(
            tip_x + dx * along - dy * across,
            tip_y + dy * along + dx * across,
        )
    };
    painter.add(egui::Shape::convex_polygon(
        vec![at(5.0, 0.0), at(-0.6, -3.6), at(-0.6, 3.6)],
        color,
        egui::Stroke::NONE,
    ));
}

/// The shown folder's name above the Grid or Loupe. In the Grid it ends in
/// the slide show's Play button. In the Loupe it adds a back arrow to the
/// Grid and the open photo's name and dimensions.
fn folder_title_bar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let name = if app.on_results() {
        (t().results_for)(app.search_text().unwrap_or_default())
    } else {
        app.folder_sel()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()
    };
    egui::Panel::top("folder_title").show_inside(ui, |ui| {
        ui.add_space(font_size::px(ui.style(), 4.0));
        ui.horizontal(|ui| {
            if app.mode() == ViewMode::Loupe
                && ui
                    .add(egui::Button::new(
                        egui::RichText::new("\u{2190}").size(font_size::px(ui.style(), 18.0)),
                    ))
                    .on_hover_text(t().back_to_grid_tip)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                out.actions.push(UiAction::EnterGrid);
            }
            if app.mode() != ViewMode::Loupe {
                // The controls take their room first, so a long folder name is
                // cut short rather than drawn over them.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    toolbar::slideshow_buttons(ui, app, out);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let name = egui::RichText::new(name)
                            .size(font_size::px(ui.style(), 18.0))
                            .strong();
                        let room = ui.available_width();
                        #[cfg(not(target_arch = "wasm32"))]
                        let room = room - search::folder_field_room(ui, app);
                        ui.scope(|ui| {
                            ui.set_max_width(room.max(0.0));
                            ui.add(egui::Label::new(name).truncate());
                        });
                        #[cfg(not(target_arch = "wasm32"))]
                        if app.search_on() {
                            search::folder_field(ui, app, out);
                            search::status(ui, app, out);
                        }
                    });
                });
            } else {
                loupe_title(ui, app, name, out);
            }
        });
        // Under the folder's name in the Grid and the Loupe, Develop
        // included, for the whole read-only visit.
        if let Some(why) = app.folder_read_only_text() {
            form::error(ui, &why);
        }
        #[cfg(not(target_arch = "wasm32"))]
        search::missing(ui, app);
        ui.add_space(font_size::px(ui.style(), 4.0));
    });
}

/// In a slide show, the last photo over the one shown, fading out.
fn slide_fade(ui: &egui::Ui, app: &App) {
    let Some((id, opacity)) = app.slide_fade() else {
        return;
    };
    let ctx = ui.ctx();
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("slide_fade"));
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ctx.layer_painter(layer).image(
        id,
        ctx.content_rect(),
        uv,
        egui::Color32::WHITE.gamma_multiply(opacity),
    );
    ctx.request_repaint();
}

/// `fx / IMG_1.JPG` beside the Loupe's back arrow, and at the row's right end
/// the dimensions, the decode's signal bars and the full-screen button. The dimensions are smaller
/// and wait for the photo's metadata. `ui.horizontal` centers each label on
/// the row, so the sizes line up on one center line.
fn loupe_title(ui: &mut egui::Ui, app: &App, folder: String, out: &mut FrameOutput) {
    let size = font_size::px(ui.style(), 15.0);
    let gap = font_size::px(ui.style(), 6.0);
    let dim = theme::colors(ui.ctx()).label;
    ui.label(egui::RichText::new(folder).size(size).strong());
    let Some(path) = app.selected_path() else {
        return;
    };
    let Some(name) = crate::apple_photos::display_name(&path) else {
        return;
    };
    ui.add_space(gap);
    ui.label(egui::RichText::new("/").size(size).color(dim));
    ui.add_space(gap);
    ui.label(egui::RichText::new(name).size(size));
    #[cfg(not(target_arch = "wasm32"))]
    if app.on_results() {
        ui.add_space(gap);
        if ui.button(t().go_to_folder).clicked() {
            out.actions.push(UiAction::GoToFolder);
        }
    }
    // Right to left: the full-screen button sits at the far right, the
    // signal bars and the dimensions before it.
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.add_space(gap);
        if app.fullscreen_available() {
            if fullscreen_button(ui, size).clicked() {
                out.actions.push(UiAction::ToggleFullscreen);
            }
            ui.add_space(2.0 * gap);
        }
        if let Some(tier) = app.shown_tier() {
            shown_tier_bars(ui, tier, size);
            ui.add_space(2.0 * gap);
        }
        if let Some((w, h)) = app.current_metadata().and_then(|m| m.source_size) {
            ui.label(
                egui::RichText::new(format!("{w} \u{d7} {h}"))
                    .size(font_size::px(ui.style(), 12.0))
                    .color(dim),
            );
        }
    });
}

/// Four corner brackets, the usual mark for full screen, sized to the title
/// text and lit on hover.
fn fullscreen_button(ui: &mut egui::Ui, text_size: f32) -> egui::Response {
    let colors = theme::colors(ui.ctx());
    let side = 0.9 * text_size;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    let color = if response.hovered() {
        colors.value
    } else {
        colors.label
    };
    let stroke = egui::Stroke::new((0.12 * text_size).max(1.5), color);
    let arm = 0.35 * side;
    let painter = ui.painter();
    for (corner, dx, dy) in [
        (rect.left_top(), 1.0, 1.0),
        (rect.right_top(), -1.0, 1.0),
        (rect.left_bottom(), 1.0, -1.0),
        (rect.right_bottom(), -1.0, -1.0),
    ] {
        painter.line(
            vec![
                corner + egui::vec2(dx * arm, 0.0),
                corner,
                corner + egui::vec2(0.0, dy * arm),
            ],
            stroke,
        );
    }
    response
        .on_hover_text(t().fullscreen_tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Four bars of rising height, like a phone's signal meter, that name the
/// decode on screen. More bars is more detail: one for the thumbnail, two for
/// the file's embedded JPEG, three for a smaller decode, four for full
/// resolution. Unlit bars stay faint, so the meter keeps its shape at every
/// level.
fn shown_tier_bars(ui: &mut egui::Ui, tier: ShownTier, text_size: f32) {
    const BARS: usize = 4;
    let colors = theme::colors(ui.ctx());
    let (lit, tip) = match tier {
        ShownTier::Thumb => (1, t().shown_thumb_tip),
        ShownTier::Embedded => (2, t().shown_embedded_tip),
        ShownTier::Preview => (3, t().shown_preview_tip),
        ShownTier::Full => (4, t().shown_full_tip),
    };
    let color = colors.value;
    let unlit = colors.label.gamma_multiply(0.3);
    let height = 0.75 * text_size;
    let bar = (0.15 * text_size).max(2.0);
    let gap = (0.08 * text_size).max(1.0);
    let width = BARS as f32 * bar + (BARS - 1) as f32 * gap;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    for i in 0..BARS {
        let h = height * (i + 1) as f32 / BARS as f32;
        let x = rect.left() + i as f32 * (bar + gap);
        let r = egui::Rect::from_min_max(
            egui::pos2(x, rect.bottom() - h),
            egui::pos2(x + bar, rect.bottom()),
        );
        let fill = if i < lit { color } else { unlit };
        ui.painter().rect_filled(r, 0.25 * bar, fill);
    }
    response.on_hover_text(tip);
}

/// A status message (such as an export result) shown bottom-center for a few
/// seconds.
fn status_toast(ui: &egui::Ui, app: &App) {
    let Some((kind, text)) = app.status() else {
        return;
    };
    let colors = theme::colors(ui.ctx()).toast(kind);
    let screen = ui.ctx().content_rect();
    egui::Area::new(egui::Id::new("status_toast"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(screen.center().x, screen.max.y - 48.0))
        .pivot(egui::Align2::CENTER_CENTER)
        // The toast repaints only every 250 ms, which stretches egui's fade-in
        // into a washed-out first half second.
        .fade_in(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .fill(colors.fill)
                .stroke(egui::Stroke::new(1.5_f32, colors.stroke))
                .corner_radius(8)
                .inner_margin(egui::Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    // One line: a wrapped toast reads as two messages.
                    ui.add(
                        egui::Label::new(egui::RichText::new(text).color(colors.text).strong())
                            .extend(),
                    );
                });
        });
    // Keep repainting until the toast expires so it clears on its own.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(250));
}

fn label_name(label: crate::sidecar::ColorLabel) -> &'static str {
    use crate::sidecar::ColorLabel::*;
    let m = &t().menu;
    match label {
        Red => m.label_red,
        Yellow => m.label_yellow,
        Green => m.label_green,
        Blue => m.label_blue,
        Purple => m.label_purple,
    }
}

fn label_color(label: crate::sidecar::ColorLabel) -> egui::Color32 {
    use crate::sidecar::ColorLabel::*;
    match label {
        Red => egui::Color32::from_rgb(230, 70, 70),
        Yellow => egui::Color32::from_rgb(235, 200, 60),
        Green => egui::Color32::from_rgb(80, 190, 90),
        Blue => egui::Color32::from_rgb(70, 130, 230),
        Purple => egui::Color32::from_rgb(160, 90, 210),
    }
}

/// The tint a photo's pixels are drawn with: a reject fades toward the
/// background, as in Lightroom, so it reads as set aside while still in view.
fn photo_tint(flag: Option<Flag>) -> egui::Color32 {
    match flag {
        Some(Flag::Reject) => egui::Color32::WHITE.gamma_multiply(0.35),
        _ => egui::Color32::WHITE,
    }
}

/// Paints flag state `flag`'s icon into `rect`: a square flag on a pole for
/// Picked, the same with a cross inside it for Rejected, and a ring for
/// Unflagged. `filled` paints the flag solid, else as an outline; the ring
/// is always an outline. Drawn with strokes rather than a glyph so it needs
/// no font coverage.
fn paint_flag(
    painter: &egui::Painter,
    rect: egui::Rect,
    flag: Option<Flag>,
    color: egui::Color32,
    filled: bool,
) {
    let at = |x: f32, y: f32| rect.min + egui::vec2(x * rect.width(), y * rect.height());
    let stroke = egui::Stroke::new((rect.width() * 0.1).max(1.2), color);
    let Some(flag) = flag else {
        painter.circle_stroke(rect.center(), rect.width() * 0.34, stroke);
        return;
    };
    painter.line_segment([at(0.18, 0.06), at(0.18, 0.96)], stroke);
    let cloth = egui::Rect::from_min_max(at(0.18, 0.08), at(0.9, 0.62));
    if filled {
        painter.rect_filled(cloth, 0.0, color);
    } else {
        painter.rect_stroke(cloth, 0.0, stroke, egui::StrokeKind::Inside);
    }
    if flag == Flag::Reject {
        // On a solid flag the cross is cut out in black so it still reads.
        let cross = if filled {
            egui::Stroke::new(stroke.width, egui::Color32::from_black_alpha(220))
        } else {
            stroke
        };
        let x = cloth.shrink2(egui::vec2(cloth.width() * 0.28, cloth.height() * 0.24));
        painter.line_segment([x.left_top(), x.right_bottom()], cross);
        painter.line_segment([x.right_top(), x.left_bottom()], cross);
    }
}

/// A flag state's color: green for Picked, the danger red for Rejected, and
/// `neutral` for Unflagged.
fn flag_color(
    colors: &theme::Palette,
    flag: Option<Flag>,
    neutral: egui::Color32,
) -> egui::Color32 {
    match flag {
        Some(Flag::Pick) => colors.pick,
        Some(Flag::Reject) => colors.danger,
        None => neutral,
    }
}

/// A selectable button that doesn't shift its neighbors. egui draws a
/// button's border and padding only while it is selected or hovered, which
/// would move the row by the border's width. Here the idle frame is there but
/// transparent, so the space is always reserved.
fn flat_toggle<'a>(
    ui: &mut egui::Ui,
    selected: bool,
    text: impl Into<egui::WidgetText> + 'a,
) -> egui::Response {
    ui.scope(|ui| {
        let idle = &mut ui.visuals_mut().widgets.inactive;
        idle.weak_bg_fill = egui::Color32::TRANSPARENT;
        idle.bg_stroke.color = egui::Color32::TRANSPARENT;
        ui.add(egui::Button::selectable(selected, text.into()).frame_when_inactive(true))
    })
    .inner
}

/// A clickable flag-state icon `side` wide: solid when the whole selection
/// is in that state, half-transparent when part of it is, and outlined in
/// `idle` when none is, taking its own color on hover. `neutral` colors the
/// Unflagged circle.
fn flag_button(
    ui: &mut egui::Ui,
    flag: Option<Flag>,
    coverage: FlagCoverage,
    side: f32,
    (neutral, idle): (egui::Color32, egui::Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    paint_flag_mark(ui, rect, flag, coverage, (neutral, idle), resp.hovered());
    resp
}

/// The icon `flag_button` draws, for a caller that places its own hit area.
fn paint_flag_mark(
    ui: &egui::Ui,
    rect: egui::Rect,
    flag: Option<Flag>,
    coverage: FlagCoverage,
    (neutral, idle): (egui::Color32, egui::Color32),
    hovered: bool,
) {
    let full = flag_color(&theme::colors(ui.ctx()), flag, neutral);
    let (color, filled) = match coverage {
        FlagCoverage::All => (full, true),
        FlagCoverage::Some => (full.gamma_multiply(0.5), true),
        FlagCoverage::None if hovered => (full, false),
        FlagCoverage::None => (idle, false),
    };
    paint_flag(
        ui.painter(),
        rect.shrink(rect.width() * 0.1),
        flag,
        color,
        filled,
    );
}

/// Stars as a compact string, e.g. 3 → "★★★☆☆".
fn star_string(stars: u8) -> String {
    let s = stars.min(5) as usize;
    let mut out = String::new();
    for _ in 0..s {
        out.push('\u{2605}'); // ★
    }
    for _ in s..5 {
        out.push('\u{2606}'); // ☆
    }
    out
}

/// Outline `resp` if it is the Toolbar's keyboard-cursor control `idx`, and
/// move keyboard focus to it on click. `idx` is a position in
/// `toolbar::ToolbarControl::drawn`.
fn toolbar_focus_sync(
    ui: &egui::Ui,
    app: &App,
    idx: usize,
    resp: &egui::Response,
    out: &mut FrameOutput,
) {
    if app.focus() == Region::Toolbar
        && app.focus_level() == FocusLevel::Entered
        && app.toolbar_focus() == idx
    {
        ui.painter().rect_stroke(
            resp.rect.expand(2.0),
            2.0,
            egui::Stroke::new(2.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Outside,
        );
    }
    if resp.clicked() {
        out.actions.push(UiAction::FocusToolbar(idx));
    }
}

/// Outline a panel selected with F6. The Develop panel keeps the outline while
/// one of its sliders is active.
fn region_focus_marker(ui: &egui::Ui, app: &App, region: Region) {
    let selected = app.focus() == region && app.focus_level() == FocusLevel::Selected;
    let develop_active = region == Region::Develop && app.focus() == Region::Develop;
    if selected || develop_active {
        ui.painter().rect_stroke(
            ui.min_rect().expand(1.0),
            2.0,
            egui::Stroke::new(1.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Outside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::loupe::*;
    use crate::decode::image_decode::Gps;

    #[test]
    fn file_sizes_use_decimal_units() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(45_300), "45.3 KB");
        assert_eq!(format_file_size(3_738_709), "3.7 MB");
        assert_eq!(
            format_file_size(999_990),
            "1.0 MB",
            "rounding carries up a unit"
        );
        assert_eq!(format_file_size(52_000_000_000), "52.0 GB");
    }

    #[test]
    fn dimensions_show_megapixels() {
        assert_eq!(format_dimensions(4032, 3024), "4032 \u{d7} 3024 (12.2 MP)");
    }

    #[test]
    fn focal_length_keeps_a_decimal_only_when_it_has_one() {
        assert_eq!(format_focal_length(50.0), "50 mm");
        assert_eq!(format_focal_length(4.2), "4.2 mm");
    }

    #[test]
    fn exposure_bias_is_signed_and_zero_is_bare() {
        assert_eq!(format_exposure_bias(4.0 / 3.0), "+1.3 EV");
        assert_eq!(format_exposure_bias(-2.0 / 3.0), "-0.7 EV");
        assert_eq!(format_exposure_bias(0.0), "0 EV");
        assert_eq!(format_exposure_bias(-0.0), "0 EV");
    }

    #[test]
    fn coordinates_show_the_hemisphere_instead_of_a_sign() {
        assert_eq!(format_latitude(37.5385117), "37.53851\u{b0} N");
        assert_eq!(format_latitude(-33.86), "33.86000\u{b0} S");
        assert_eq!(format_longitude(-122.2409883), "122.24099\u{b0} W");
        assert_eq!(format_longitude(151.2), "151.20000\u{b0} E");
        assert_eq!(format_altitude(-12.5), "-12 m");
    }

    #[test]
    fn maps_link_keeps_the_signs() {
        let gps = Gps {
            lat: -33.86,
            lon: 151.2,
            alt: None,
        };
        assert_eq!(
            maps_url(&gps),
            "https://www.google.com/maps/search/?api=1&query=-33.860000,151.200000"
        );
    }

    #[test]
    fn format_shutter_sub_second_is_a_fraction() {
        assert_eq!(format_shutter(1.0 / 250.0), "1/250s");
        assert_eq!(format_shutter(1.0 / 60.0), "1/60s");
    }

    #[test]
    fn format_shutter_whole_seconds_has_no_decimal() {
        assert_eq!(format_shutter(2.0), "2s");
        assert_eq!(format_shutter(10.0), "10s");
    }

    #[test]
    fn format_shutter_fractional_seconds_keeps_one_decimal() {
        assert_eq!(format_shutter(1.6), "1.6s");
    }

    #[test]
    fn exposure_parts_follow_lightroom_order() {
        let meta = crate::decode::image_decode::ImageMetadata {
            f_number: Some(2.8),
            iso: Some(200),
            exposure_time: Some(1.0 / 125.0),
            focal_length: Some(55.0),
            ..Default::default()
        };
        assert_eq!(
            exposure_parts(&meta),
            ["ISO 200", "55 mm", "f/2.8", "1/125 s"]
        );
    }

    #[test]
    fn exposure_parts_omit_missing_fields() {
        let meta = crate::decode::image_decode::ImageMetadata {
            exposure_time: Some(2.0),
            ..Default::default()
        };
        assert_eq!(exposure_parts(&meta), ["2 s"]);
    }
}
