use super::*;
use std::path::{Path, PathBuf};

use crate::jobs::thumbnail::THUMB_PX;
use crate::navigation::Cmp;
use crate::persist::groups::{Group, GroupId};
use crate::sidecar::Flag;

impl App {
    pub(crate) fn mode(&self) -> ViewMode {
        self.mode
    }

    /// The location LightPhotos keeps for `path`, such as one from a GPX
    /// track. The file's own GPS, in its metadata, wins over it.
    pub(crate) fn stored_location(&self, path: &Path) -> Option<&crate::geotag::GeoTag> {
        self.folder_store.location(path)
    }

    /// The group whose collapsed stack is the cell at `pos`. `None` for a
    /// single, and for any cell of an expanded stack, which acts as a single
    /// photo.
    pub(crate) fn group_at(&self, pos: usize) -> Option<(&GroupId, &Group)> {
        let (id, group, cover) = self.stack_at(pos)?;
        (cover && !self.expanded_stacks.contains(id)).then_some((id, group))
    }

    /// The stack badge the cell at `pos` carries: its stack, the stack's
    /// full size, and whether it is expanded. A collapsed stack's cover and
    /// every cell of an expanded stack carry one.
    pub(crate) fn stack_badge_at(&self, pos: usize) -> Option<(&GroupId, usize, bool)> {
        let (id, group, cover) = self.stack_at(pos)?;
        let expanded = self.expanded_stacks.contains(id);
        (cover || expanded).then_some((id, group.members().len(), expanded))
    }

    /// Opening cell `pos` opens Compare: it is a collapsed stack with no
    /// representative chosen.
    pub(super) fn opens_in_compare(&self, pos: usize) -> bool {
        self.stack_at(pos).is_some_and(|(id, group, cover)| {
            cover && group.rep().is_none() && !self.expanded_stacks.contains(id)
        })
    }

    /// The stack the photo in cell `pos` belongs to, collapsed or not, and
    /// whether the photo is its cover.
    fn stack_at(&self, pos: usize) -> Option<(&GroupId, &Group, bool)> {
        let idx = *self.visible.get(pos)?;
        let name = self.playlist.as_ref()?.entry(idx)?.file_name()?;
        let groups = self.folder_store.groups()?;
        let id = groups.group_of(name)?;
        let group = groups.get(id)?;
        Some((id, group, group.cover() == name))
    }

    pub(crate) fn selected_groups(&self) -> Vec<(GroupId, Group)> {
        let mut seen = std::collections::HashSet::new();
        self.selected_cells()
            .into_iter()
            .filter_map(|p| self.group_at(p))
            .filter(|(id, _)| seen.insert(*id))
            .map(|(id, g)| (id.clone(), g.clone()))
            .collect()
    }

    /// Group Selected applies: two or more cells, none of them a group.
    pub(crate) fn group_available(&self) -> bool {
        let cells = self.selected_cells();
        cells.len() >= 2 && cells.iter().all(|&p| self.group_at(p).is_none())
    }

    pub(crate) fn selection_has_group(&self) -> bool {
        self.selected_cells()
            .into_iter()
            .any(|p| self.group_at(p).is_some())
    }

    /// Whether a folder or file is open. `false` means the landing page shows.
    pub(crate) fn has_playlist(&self) -> bool {
        self.playlist.is_some()
    }

    /// Whether a folder picker is open. Always false on native, where the
    /// picker blocks the main thread. The web picker is async.
    pub(crate) fn folder_pick_pending(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.web.folder_pending()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    /// The saved looks, in the order rows render.
    pub(crate) fn presets(&self) -> &[crate::persist::presets::Preset] {
        self.presets.presets()
    }

    /// The catalog's preset folders, each with its last scan.
    pub(crate) fn preset_folder_states(&self) -> &[(PathBuf, super::FolderState)] {
        &self.preset_folders
    }

    /// The open name prompt's text, and whether it renames an existing preset.
    pub(crate) fn preset_name_edit(&self) -> Option<(String, bool)> {
        self.preset_name_edit
            .as_ref()
            .map(|(name, target)| (name.clone(), target.is_some()))
    }

    /// Name of the preset awaiting delete confirmation, if any.
    pub(crate) fn pending_preset_delete_name(&self) -> Option<String> {
        let Some(PendingConfirm::DeletePreset(id)) = self.pending_confirm else {
            return None;
        };
        self.presets.get(id).map(|p| p.name.clone())
    }

    pub(crate) fn focus(&self) -> Region {
        self.focus
    }

    pub(crate) fn focus_level(&self) -> FocusLevel {
        self.focus_level
    }

    pub(crate) fn develop_focus(&self) -> usize {
        self.develop_focus
    }

    /// What the Sliders page shows of the sliders that share rows.
    pub(crate) fn slider_view(&self) -> crate::develop::SliderView {
        crate::develop::SliderView {
            mixer_axis: self.mixer_axis,
            monochrome: self.selection_is_monochrome(),
            grade_zone: self.grade_zone,
            collapsed: self.collapsed_sections,
        }
    }

    pub(crate) fn develop_tab(&self) -> DevelopTab {
        self.develop_tab
    }

    pub(crate) fn toolbar_focus(&self) -> usize {
        self.toolbar_focus
    }

    /// The tops of the folder tree, in the order the tree shows them.
    pub(crate) fn folder_roots(&self) -> &[PathBuf] {
        self.catalog.folders()
    }

    /// The open catalog's name, for the Folders panel heading.
    pub(crate) fn catalog_name(&self) -> &str {
        self.catalog.name()
    }

    /// Catalogs opened before, newest first.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn recent_catalogs(&self) -> &[crate::persist::catalog::CatalogRef] {
        &self.recent_catalogs
    }

    /// Every catalog in this browser, by name.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn recent_catalogs(&self) -> &[crate::persist::catalog::CatalogRef] {
        self.known_catalogs()
    }

    pub(crate) fn is_open_catalog(&self, at: &crate::persist::catalog::CatalogRef) -> bool {
        self.catalog.at() == at
    }

    /// Whether `root` wasn't a folder when last checked.
    pub(crate) fn is_missing_root(&self, root: &Path) -> bool {
        self.missing_roots.contains(root)
    }

    /// The folder whose images are in the grid.
    pub(crate) fn folder_sel(&self) -> Option<PathBuf> {
        self.folder_sel.clone()
    }

    pub(crate) fn is_expanded(&self, dir: &Path) -> bool {
        self.expanded.contains(dir)
    }

    /// The cached subdirectories of `dir`. Empty if not cached yet.
    pub(crate) fn subdirs(&self, dir: &Path) -> &[PathBuf] {
        self.subdirs.get(dir).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Whether `dir` has subfolders, so the tree draws a chevron. False until
    /// its listing lands.
    pub(crate) fn has_subdirs(&self, dir: &Path) -> bool {
        self.subdirs.get(dir).is_some_and(|v| !v.is_empty())
    }

    pub(crate) fn filter(&self) -> Option<(Cmp, u8)> {
        self.filter
    }

    pub(crate) fn flag_filter(&self) -> crate::navigation::FlagSet {
        self.flag_filter
    }

    pub(crate) fn label_filter(&self) -> &[crate::sidecar::ColorLabel] {
        &self.label_filter
    }

    /// The comparator the toolbar will apply to the next star-level click.
    pub(crate) fn filter_cmp(&self) -> Cmp {
        self.filter_cmp
    }

    pub(crate) fn show_help(&self) -> bool {
        self.show_help
    }

    /// The items ticked in the open Copy Settings, `None` when closed.
    pub(crate) fn copy_dialog(&self) -> Option<crate::develop::copy::CopyItems> {
        self.copy_dialog.as_ref().map(|(_, s)| *s)
    }

    pub(crate) fn show_settings(&self) -> bool {
        self.show_settings
    }

    /// Whether a question about Search is up.
    pub(crate) fn search_question_open(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.search_question().is_some();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// Whether a right click on a photo opens its menu: nothing that holds
    /// the keyboard is up, which is when the menu's keys would act too.
    pub(crate) fn photo_menu_available(&self) -> bool {
        self.tool == LoupeTool::None
            && self.preset_name_edit.is_none()
            && !self.confirm_open()
            && !self.cropping()
            && !self.show_settings
            && !self.search_question_open()
            && !self.catalog_prompt_open()
    }

    /// Whether the browser's New Catalog name prompt is up.
    pub(crate) fn catalog_prompt_open(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        return self.catalog_name_edit().is_some();
        #[cfg(not(target_arch = "wasm32"))]
        false
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn apple_tone_curve(&self) -> bool {
        crate::decode::image_decode::apple_tone_curve()
    }

    /// Longest-side size in pixels for the loupe's screen-fit preview decode.
    /// `win_size` is already in physical pixels, so don't scale it by the DPI
    /// factor again.
    pub(super) fn preview_px(&self) -> u32 {
        preview_target_px(self.win_size.0.max(self.win_size.1))
    }

    /// Position of the selection within `visible`. `None` until the user
    /// clicks or presses an arrow key.
    pub(crate) fn sel(&self) -> Option<usize> {
        self.sel
    }

    pub(crate) fn visible_len(&self) -> usize {
        self.visible.len()
    }

    /// How many photos pass the filters, every member of a shown group
    /// included.
    pub(crate) fn shown_photos(&self) -> usize {
        self.shown_photos
    }

    /// How many photos the folder or collection holds.
    pub(crate) fn total_photos(&self) -> usize {
        self.playlist.as_ref().map_or(0, |pl| pl.entries().len())
    }

    pub(crate) fn set_grid_cols(&mut self, cols: usize) {
        self.grid_cols = cols.max(1);
    }

    /// The grid's on-screen cell range `[start, end)`. Thumbnails load only
    /// for these cells.
    pub(crate) fn set_visible_grid_range(&mut self, start: usize, end: usize) {
        self.grid_range = (start, end);
    }

    pub(crate) fn grid_range(&self) -> (usize, usize) {
        self.grid_range
    }

    pub(crate) fn clear_cell_rects(&mut self) {
        self.cell_rects.clear();
        self.badge_rects.clear();
    }

    pub(crate) fn record_badge_rect(&mut self, pos: usize, rect: egui::Rect) {
        self.badge_rects.push((pos, rect));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn badge_rect(&self, pos: usize) -> Option<egui::Rect> {
        self.badge_rects
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, r)| *r)
    }

    pub(crate) fn record_cell_rect(&mut self, pos: usize, rect: egui::Rect) {
        self.cell_rects.push((pos, rect));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn cell_rect(&self, pos: usize) -> Option<egui::Rect> {
        self.cell_rects
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, r)| *r)
    }

    pub(crate) fn selected_positions(&self) -> Vec<usize> {
        self.selected.iter().copied().collect()
    }

    /// Screen pixels per source pixel, as a percentage.
    pub(crate) fn zoom_percent(&self) -> f32 {
        self.zoom() * 100.0
    }

    pub(crate) fn zoom_rel(&self) -> f32 {
        self.zoom_rel
    }

    pub(crate) fn take_grid_scroll(&mut self) -> Option<super::results::GridScroll> {
        self.grid_scroll.take()
    }

    /// The filmstrip's on-screen cell range `[start, end)`.
    pub(crate) fn set_visible_strip_range(&mut self, start: usize, end: usize) {
        self.strip_range = (start, end);
    }

    /// The filmstrip's on-screen cell range as of last frame.
    pub(crate) fn strip_range(&self) -> (usize, usize) {
        self.strip_range
    }

    /// Where each filmstrip cell sits, for cells `cell_h` tall with the
    /// thumbnail `inset` from the cell's edge and `spacing` between cells.
    /// Rebuilt only when the photos shown, a thumbnail's shape or these sizes
    /// change. Also returns how far a thumbnail's new shape moved the first
    /// cell on screen, so the strip can scroll by as much and hold still.
    pub(crate) fn strip_layout(
        &mut self,
        cell_h: f32,
        inset: f32,
        spacing: f32,
    ) -> (std::sync::Arc<super::thumbs::StripLayout>, f32) {
        let old = self
            .strip_layout
            .take()
            .filter(|old| old.built_for(self.visible.len(), cell_h, inset, spacing));
        if let Some(old) = old.as_ref().filter(|_| !self.strip_aspects_changed) {
            self.strip_layout = Some(old.clone());
            return (old.clone(), 0.0);
        }
        self.strip_aspects_changed = false;
        let playlist = self.playlist.as_ref();
        let aspects = self.visible.iter().map(|&i| {
            let path = playlist?.entry(i)?;
            self.thumb_aspect.get(path).copied()
        });
        let layout = std::sync::Arc::new(super::thumbs::StripLayout::new(
            aspects, cell_h, inset, spacing,
        ));
        let anchor = self.strip_range.0;
        let shift = match (old.and_then(|o| o.cell(anchor)), layout.cell(anchor)) {
            (Some((was, _)), Some((now, _))) => now - was,
            _ => 0.0,
        };
        self.strip_layout = Some(layout.clone());
        (layout, shift)
    }

    /// Record the shape of a thumbnail that just arrived. A new shape
    /// rebuilds the filmstrip's layout.
    pub(super) fn remember_thumb_shape(&mut self, path: &std::path::Path, w: u32, h: u32) {
        if h == 0 {
            return;
        }
        let aspect = w as f32 / h as f32;
        // One photo's thumbnails at different sizes round their sides
        // differently, so their ratios differ by a few hundredths.
        if self
            .thumb_aspect
            .get(path)
            .is_some_and(|&a| (a - aspect).abs() <= a * 0.02)
        {
            return;
        }
        self.thumb_aspect.insert(path.to_path_buf(), aspect);
        self.strip_aspects_changed = true;
    }

    /// Rating of the visible cell at `pos`. 0 when unrated or out of range.
    pub(crate) fn rating_at(&self, pos: usize) -> u8 {
        self.visible
            .get(pos)
            .and_then(|&i| self.playlist.as_ref().and_then(|pl| pl.entry(i)))
            .map(|p| self.rating_of(p))
            .unwrap_or(0)
    }

    /// Color label of the visible cell at `pos`.
    pub(crate) fn label_at(&self, pos: usize) -> Option<crate::sidecar::ColorLabel> {
        self.visible
            .get(pos)
            .and_then(|&i| self.playlist.as_ref().and_then(|pl| pl.entry(i)))
            .and_then(|p| self.folder_store.label(p))
    }

    /// Flag of the visible cell at `pos`. `None` when unflagged or out of range.
    pub(crate) fn flag_at(&self, pos: usize) -> Option<Flag> {
        self.visible
            .get(pos)
            .and_then(|&i| self.playlist.as_ref().and_then(|pl| pl.entry(i)))
            .and_then(|p| self.flag_of(p))
    }

    /// How much of the selection is in flag state `flag` (`None` being
    /// Unflagged): all of it, some, or none. Nothing selected counts as none.
    pub(crate) fn selection_flag_coverage(&self, flag: Option<Flag>) -> FlagCoverage {
        self.selection_summary(false).flag_coverage(flag)
    }

    /// The selection's ratings, flags and, with `with_score`, scores, read
    /// in one pass. Each is a hashed lookup per selected photo, so a
    /// 20 000-photo selection pays for it once per frame, not once per
    /// reader.
    pub(crate) fn selection_summary(&self, with_score: bool) -> SelectionSummary {
        let scored = with_score && self.scoring_available();
        let mut summary = SelectionSummary::default();
        let mut rating: Option<(u8, u8)> = None;
        for p in self.selected_path_refs() {
            let r = self.rating_of(p);
            rating = Some(rating.map_or((r, r), |(lo, hi)| (lo.min(r), hi.max(r))));
            summary.total += 1;
            summary.flagged[SelectionSummary::slot(self.flag_of(p))] += 1;
            if let Some((stored, stale)) = scored.then(|| self.folder_store.score(p)).flatten() {
                let v = stored.score.value;
                summary.score_span = Some(match summary.score_span {
                    None => (v, v, stale),
                    Some((lo, hi, any)) => (v.min(lo), v.max(hi), any || stale),
                });
            }
        }
        summary.rating_span = rating.unwrap_or((0, 0));
        summary
    }

    pub(crate) fn selected_label(&self) -> Option<crate::sidecar::ColorLabel> {
        self.selected_path()
            .and_then(|p| self.folder_store.label(&p))
    }

    #[cfg(test)]
    pub(crate) fn selected_rating(&self) -> u8 {
        self.selected_path()
            .map(|p| self.rating_of(&p))
            .unwrap_or(0)
    }

    /// The lowest and highest rating across the selection, `(0, 0)` when
    /// nothing is selected.
    pub(crate) fn selection_rating_span(&self) -> (u8, u8) {
        self.selection_summary(false).rating_span
    }

    /// The thumbnail texture and its size for the visible cell at `pos`, if
    /// uploaded.
    pub(crate) fn thumb_texture_for(&self, pos: usize) -> Option<(egui::TextureId, u32, u32)> {
        let idx = *self.visible.get(pos)?;
        let path = self.playlist.as_ref()?.entry(idx)?;
        self.thumb_texture_for_path(path)
    }

    /// The file name of the photo in the visible cell at `pos`, for the
    /// cell's accessible name so a screen reader doesn't read a blank button.
    pub(crate) fn cell_label(&self, pos: usize) -> Option<String> {
        let idx = *self.visible.get(pos)?;
        let path = self.playlist.as_ref()?.entry(idx)?;
        crate::apple_photos::display_name(path)
    }

    /// Whether the thumbnail for the visible cell at `pos` failed to decode
    /// for good, as opposed to still loading.
    pub(crate) fn thumb_failed_at(&self, pos: usize) -> bool {
        let Some(path) = self
            .visible
            .get(pos)
            .and_then(|&i| self.playlist.as_ref()?.entry(i))
        else {
            return false;
        };
        self.loader
            .as_ref()
            .is_some_and(|l| l.thumb_failed(path, THUMB_PX))
    }

    fn thumb_texture_for_path(&self, path: &Path) -> Option<(egui::TextureId, u32, u32)> {
        let tex = self.thumb_tex.get(&(path.to_path_buf(), THUMB_PX))?;
        Some((tex.id, tex.width, tex.height))
    }
}

/// Round a window's longest side (physical pixels) up to the preview decode
/// size, clamped to the tier's bounds. The result is part of the preview cache
/// key, so rounding stops a window resize from re-decoding on every pixel.
fn preview_target_px(longest_physical: f32) -> u32 {
    let longest = longest_physical.max(1.0) as u32;
    let quantized = longest.div_ceil(PREVIEW_QUANTUM) * PREVIEW_QUANTUM;
    quantized.clamp(PREVIEW_MIN, PREVIEW_MAX)
}

// A preview no larger than a thumbnail would add no detail when swapped in.
const _: () = assert!(PREVIEW_MIN > THUMB_PX);

/// What [`App::selection_summary`] read off the selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SelectionSummary {
    /// The lowest and highest rating, `(0, 0)` when nothing is selected.
    pub(crate) rating_span: (u8, u8),
    /// The lowest and highest stored score and whether any went stale.
    /// `None` while none is scored, or when asked not to read scores.
    pub(crate) score_span: Option<(u8, u8, bool)>,
    total: usize,
    /// Photos Unflagged, Picked and Rejected.
    flagged: [usize; 3],
}

impl SelectionSummary {
    fn slot(flag: Option<Flag>) -> usize {
        match flag {
            None => 0,
            Some(Flag::Pick) => 1,
            Some(Flag::Reject) => 2,
        }
    }

    /// How much of the selection is in flag state `flag`. Nothing selected
    /// counts as none.
    pub(crate) fn flag_coverage(&self, flag: Option<Flag>) -> FlagCoverage {
        match self.flagged[Self::slot(flag)] {
            0 => FlagCoverage::None,
            n if n == self.total => FlagCoverage::All,
            _ => FlagCoverage::Some,
        }
    }
}

/// How much of a selection carries one flag, which the flag buttons draw
/// solid, half-transparent, or empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlagCoverage {
    None,
    Some,
    All,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The grid tells a failed thumbnail from one still loading.
    #[test]
    fn a_failed_thumbnail_is_not_reported_as_loading() {
        let dir = std::env::temp_dir().join(format!("lp-thumb-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a.jpg", "b.jpg"] {
            std::fs::write(dir.join(n), []).unwrap();
        }
        let mut app = App::new(None);
        app.load_playlist(Playlist::from_dir(&dir), dir.clone());
        let mut loader = crate::jobs::loader::Loader::new(
            16384,
            crate::jobs::cache_limits::CacheLimits::PLATFORM,
        );
        loader.mark_thumb_failed_external(dir.join("b.jpg"), THUMB_PX);
        app.loader = Some(loader);

        assert!(!app.thumb_failed_at(0), "a.jpg is still loading");
        assert!(app.thumb_failed_at(1));
        assert!(!app.thumb_failed_at(2), "past the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_windows_still_get_a_preview_worth_having() {
        assert_eq!(preview_target_px(1.0), PREVIEW_MIN);
        assert_eq!(preview_target_px(640.0), PREVIEW_MIN);
    }

    #[test]
    fn huge_displays_are_capped() {
        // A 6K display must not turn the "cheap" tier into a full decode.
        assert_eq!(preview_target_px(6016.0), PREVIEW_MAX);
        assert_eq!(preview_target_px(100_000.0), PREVIEW_MAX);
    }

    #[test]
    fn the_target_always_covers_the_window() {
        // A preview smaller than the window would be magnified by fit-zoom.
        for longest in [1100, 1400, 2048, 2049, 3000, 3584] {
            assert!(preview_target_px(longest as f32) >= longest.min(PREVIEW_MAX));
        }
    }

    #[test]
    fn dragging_a_window_edge_does_not_thrash_the_cache() {
        for longest in 1537..=2048 {
            assert_eq!(preview_target_px(longest as f32), 2048, "at {longest}");
        }
        assert_eq!(preview_target_px(2049.0), 2560);
    }
}
