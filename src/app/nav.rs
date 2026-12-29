use super::bulk_delete::BulkDelete;
use super::*;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::develop::{self};
#[cfg(not(target_arch = "wasm32"))]
use crate::jobs::thumbnail::THUMB_PX;
use crate::navigation::{self, flatten_visible_tree, Slot};
use crate::persist::groups::GroupId;
use crate::ui::toolbar::ToolbarControl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Cell(usize),
    Hidden(usize),
    Gone,
}

impl Place {
    pub(super) fn cell(self) -> Option<usize> {
        match self {
            Place::Cell(p) | Place::Hidden(p) => Some(p),
            Place::Gone => None,
        }
    }
}

struct Placer<'a> {
    app: &'a App,
    group_cells: HashMap<&'a GroupId, Option<usize>>,
    /// Playlist index to cell, built on first use when `visible` is not in
    /// playlist order.
    cells: Option<HashMap<usize, usize>>,
}

impl<'a> Placer<'a> {
    fn new(app: &'a App) -> Self {
        Placer {
            app,
            group_cells: HashMap::new(),
            cells: None,
        }
    }

    fn cell(&mut self, idx: usize) -> Option<usize> {
        let visible = &self.app.visible;
        if self.app.visible_in_order {
            return visible.binary_search(&idx).ok();
        }
        self.cells
            .get_or_insert_with(|| visible.iter().enumerate().map(|(p, &i)| (i, p)).collect())
            .get(&idx)
            .copied()
    }

    fn place(&mut self, idx: usize) -> Place {
        if let Some(p) = self.cell(idx) {
            return Place::Cell(p);
        }
        let (Some(pl), Some(groups)) = (self.app.playlist.as_ref(), self.app.folder_store.groups())
        else {
            return Place::Gone;
        };
        let Some(id) = pl
            .entry(idx)
            .and_then(Path::file_name)
            .and_then(|n| groups.group_of(n))
        else {
            return Place::Gone;
        };
        let cover = groups.get(id).and_then(|g| pl.index_of(g.cover()));
        let cell = match self.group_cells.get(id) {
            Some(&cell) => cell,
            None => {
                let cell = cover.and_then(|cover| self.cell(cover));
                self.group_cells.insert(id, cell);
                cell
            }
        };
        cell.map_or(Place::Gone, Place::Hidden)
    }
}

/// How [`App::recompute_cells`] orders the cells it keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reorder {
    /// By the Grid's sort.
    Sort,
    /// As they were, with any newly shown cell last.
    Keep,
}

impl App {
    pub(super) fn recompute_visible(&mut self) {
        self.recompute_cells(Reorder::Sort);
    }

    /// Reapplies the filters after a photo's stars, flag or label changed.
    /// Under a Rating or Edit Time sort the Loupe keeps its order, so the
    /// photo under the cursor doesn't jump; the Grid sorts again when it
    /// shows.
    pub(super) fn refilter_after_folder_store_change(&mut self) {
        let keep = self.mode == ViewMode::Loupe && self.sort_order().key.reads_folder_store();
        self.recompute_cells(if keep { Reorder::Keep } else { Reorder::Sort });
    }

    #[hotpath::measure]
    fn recompute_cells(&mut self, reorder: Reorder) {
        let selected_pl: Vec<usize> = self
            .selected
            .iter()
            .filter_map(|&p| self.visible.get(p).copied())
            .collect();
        let anchor_pl = self.anchor.and_then(|p| self.visible.get(p).copied());
        let sel_pl = self.selected_index();

        if self.sort_order().key.reads_files() {
            self.request_sort_meta();
        }
        let Some(pl) = &self.playlist else {
            self.visible.clear();
            self.strip_layout = None;
            self.visible_in_order = true;
            self.shown_photos = 0;
            self.sel = None;
            self.selected.clear();
            self.anchor = None;
            return;
        };
        let ratings = &self.ratings;
        let entries = pl.entries();
        let groups = self.folder_store.groups();
        let slot = |i: usize| {
            entries
                .get(i)
                .and_then(|p| p.file_name())
                .zip(groups)
                .map_or(Slot::Single, |(name, groups)| {
                    groups.slot(name, |id| self.expanded_stacks.contains(id))
                })
        };
        let (folder_store, filter, flag_filter, labels) = (
            &self.folder_store,
            self.filter,
            self.flag_filter,
            &self.label_filter,
        );
        let eyes = self.eyes_filter_on();
        let ranks = self.search_ranks();
        let passes = |i: usize| {
            entries.get(i).is_some_and(|p| {
                filter.is_none_or(|(cmp, value)| {
                    cmp.matches(ratings.get(p).copied().unwrap_or(0), value)
                }) && flag_filter.matches(folder_store.flag(p))
                    && (labels.is_empty()
                        || folder_store.label(p).is_some_and(|l| labels.contains(&l)))
                    && (!eyes || self.eyes_closed(p))
                    && ranks.is_none_or(|r| r.contains_key(p))
            })
        };
        let gone = self.bulk_delete.as_ref().map(BulkDelete::gone);
        // Every passing photo is on screen or behind a shown cover, so the
        // count is the passing photos, not the members of each shown stack.
        let shown_photos = (0..entries.len())
            .filter(|&i| passes(i) && gone.is_none_or(|g| !g.contains(&entries[i])))
            .count();
        let mut visible = navigation::grid_cells(entries.len(), slot, passes);
        // A running delete has trashed these but not yet dropped them from the
        // playlist, so hiding them here is what lets the grid shrink without
        // invalidating anything indexed by playlist position.
        if let Some(gone) = gone {
            if !gone.is_empty() {
                visible.retain(|&i| entries.get(i).is_none_or(|p| !gone.contains(p)));
            }
        }
        // An expanded stack sorts as one, by its cover or, when the cover is
        // filtered out, its first member left.
        let mut stack_heads: HashMap<&GroupId, usize> = HashMap::new();
        for &i in &visible {
            match slot(i) {
                Slot::Cover {
                    stack,
                    expanded: true,
                } => {
                    stack_heads.insert(stack, i);
                }
                Slot::Member {
                    stack,
                    expanded: true,
                } => {
                    stack_heads.entry(stack).or_insert(i);
                }
                _ => {}
            }
        }
        let head = |i: usize| match slot(i) {
            Slot::Cover {
                stack,
                expanded: true,
            }
            | Slot::Member {
                stack,
                expanded: true,
            } => stack_heads.get(stack).copied().unwrap_or(i),
            _ => i,
        };
        let path = |i: usize| entries.get(i);
        let meta = |i: usize| path(i).and_then(|p| self.sort_meta.get(p));
        let times = &self.capture_times;
        let order = self.sort_order();
        let descending = order.descending;
        let cells = &mut visible;
        let in_name_order =
            order.in_entry_order(self.on_results()) && stack_heads.is_empty() && ranks.is_none();
        match (reorder, order.key) {
            (Reorder::Sort, _) if in_name_order => {}
            (Reorder::Keep, _) => {
                let rank: HashMap<usize, usize> = self
                    .visible
                    .iter()
                    .enumerate()
                    .map(|(p, &i)| (i, p))
                    .collect();
                navigation::sort_cells(
                    cells,
                    |i| i,
                    |i| rank.get(&i).or_else(|| rank.get(&head(i))).copied(),
                    false,
                );
            }
            // A search puts its best match first, a stack at its best member.
            (Reorder::Sort, _) if ranks.is_some() => {
                let rank = |i: usize| ranks?.get(path(i)?).copied();
                let mut stacks: HashMap<&GroupId, usize> = HashMap::new();
                for i in 0..entries.len() {
                    if let (Slot::Cover { stack, .. } | Slot::Member { stack, .. }, Some(r)) =
                        (slot(i), rank(i))
                    {
                        let best = stacks.entry(stack).or_insert(r);
                        *best = r.min(*best);
                    }
                }
                let key = |i: usize| match slot(i) {
                    Slot::Single => rank(i),
                    Slot::Cover { stack, .. } | Slot::Member { stack, .. } => {
                        stacks.get(stack).copied()
                    }
                };
                navigation::sort_cells(cells, head, key, false);
            }
            (Reorder::Sort, GridSort::Name) if self.on_results() => navigation::sort_cells(
                cells,
                head,
                |i| navigation::name_key(path(i)?.file_name()),
                descending,
            ),
            // A folder's entries are in name order, and a search's best first.
            (Reorder::Sort, GridSort::Name | GridSort::Match) => {
                navigation::sort_cells(cells, head, Some, descending)
            }
            (Reorder::Sort, GridSort::Time) => navigation::sort_cells(
                cells,
                head,
                |i| path(i).and_then(|p| times.get(p).copied().flatten()),
                descending,
            ),
            (Reorder::Sort, GridSort::Modified) => {
                navigation::sort_cells(cells, head, |i| meta(i)?.modified, descending)
            }
            (Reorder::Sort, GridSort::Size) => {
                navigation::sort_cells(cells, head, |i| meta(i)?.size, descending)
            }
            // A positive finite f64's bits order as the number does.
            (Reorder::Sort, GridSort::Shutter) => navigation::sort_cells(
                cells,
                head,
                |i| meta(i)?.shutter.map(f64::to_bits),
                descending,
            ),
            (Reorder::Sort, GridSort::Quality) => navigation::sort_cells(
                cells,
                head,
                |i| folder_store.score(path(i)?).map(|(s, _)| s.score.value),
                descending,
            ),
            (Reorder::Sort, GridSort::Rating) => navigation::sort_cells(
                cells,
                head,
                |i| path(i).map(|p| ratings.get(p).copied().unwrap_or(0)),
                descending,
            ),
            (Reorder::Sort, GridSort::Edited) => {
                navigation::sort_cells(cells, head, |i| folder_store.edited(path(i)?), descending)
            }
        }
        self.visible_in_order = in_name_order || visible.is_sorted();
        self.visible = visible;
        self.strip_layout = None;
        if reorder == Reorder::Sort {
            self.sorted_revision = self.folder_store.sort_revision();
        }
        let clamped = match self.visible.len() {
            0 => None,
            n => self.sel.map(|s| s.min(n - 1)),
        };
        let mut placer = Placer::new(self);
        let cursor = sel_pl.map(|i| placer.place(i));
        let (sel, selected, anchor) =
            if self.mode == ViewMode::Loupe && matches!(cursor, Some(Place::Hidden(_))) {
                (None, BTreeSet::new(), None)
            } else {
                let selected = selected_pl
                    .iter()
                    .filter_map(|&i| placer.place(i).cell())
                    .collect();
                let anchor = anchor_pl.and_then(|i| placer.place(i).cell());
                let sel = match cursor {
                    Some(Place::Cell(p) | Place::Hidden(p)) => Some(p),
                    Some(Place::Gone) | None => clamped,
                };
                (sel, selected, anchor)
            };
        self.sel = sel;
        self.selected = selected;
        self.anchor = anchor;
        self.shown_photos = shown_photos;
        self.faces.mark_unscanned();
        // The title carries the visible count.
        self.update_window_title();
    }

    pub(super) fn place_of(&self, idx: usize) -> Place {
        Placer::new(self).place(idx)
    }

    fn want_cell(&self) -> Option<usize> {
        let want = self.want.as_deref()?;
        let pl = self.playlist.as_ref()?;
        self.place_of(pl.index_of_photo(want)?).cell()
    }

    /// Playlist index of the current selection. `None` when nothing is selected.
    pub(super) fn selected_index(&self) -> Option<usize> {
        self.visible.get(self.sel?).copied()
    }

    /// Path of the photo that single-photo actions apply to. In the Loupe
    /// with `sel` empty (the filter hid every photo, including the open one),
    /// the photo on screen.
    pub(crate) fn selected_path(&self) -> Option<PathBuf> {
        if self.mode == ViewMode::Loupe && self.sel.is_none() {
            return self.want.clone();
        }
        let pl = self.playlist.as_ref()?;
        let idx = self.selected_index()?;
        pl.entry(idx).map(|p| p.to_path_buf())
    }

    /// What the toolbar's actions act on: the Compare pane's picks while
    /// any are picked, else the selection (`selected_paths`).
    pub(crate) fn action_paths(&self) -> Vec<PathBuf> {
        let picks = self.group_picks();
        if picks.is_empty() {
            self.selected_paths()
        } else {
            picks.into_iter().map(Path::to_path_buf).collect()
        }
    }

    /// `action_paths` without building the list, for readers that run every
    /// frame.
    pub(crate) fn action_path_refs(&self) -> impl Iterator<Item = &Path> {
        let picks = self.group_picks();
        let selection = picks.is_empty().then(|| self.selected_path_refs());
        picks.into_iter().chain(selection.into_iter().flatten())
    }

    /// How many photos `action_paths` names, without building the list.
    pub(crate) fn action_count(&self) -> usize {
        match self.group_picks().len() {
            0 => self.selection_count(),
            n => n,
        }
    }

    /// Paths bulk actions apply to, in `visible` order. Falls back to `sel`,
    /// then in the Loupe to the photo on screen, like `selected_path`.
    pub(crate) fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_path_refs().map(Path::to_path_buf).collect()
    }

    /// `selected_paths` without building the list, for readers that run
    /// every frame.
    pub(crate) fn selected_path_refs(&self) -> impl Iterator<Item = &Path> {
        let want_only =
            self.mode == ViewMode::Loupe && self.selected.is_empty() && self.sel.is_none();
        let want = if want_only {
            self.want.as_deref()
        } else {
            None
        };
        let pl = if want_only {
            None
        } else {
            self.playlist.as_ref()
        };
        let sel = if self.selected.is_empty() {
            self.sel
        } else {
            None
        };
        let cells = self.selected.iter().copied().chain(sel);
        let listed = pl.map(move |pl| {
            cells
                .filter_map(|p| self.visible.get(p).copied())
                .filter_map(move |i| pl.entry(i))
        });
        want.into_iter().chain(listed.into_iter().flatten())
    }

    /// The selection with each grouped cell expanded to every member still in
    /// the folder, which is what Delete and Score act on.
    pub(crate) fn selected_member_paths(&self) -> Vec<PathBuf> {
        let cells = self.selected_cells();
        if cells.is_empty() || self.mode == ViewMode::Loupe {
            return self.selected_paths();
        }
        self.member_paths(cells)
    }

    /// Every photo behind the grid's cells, each group's members included:
    /// what the selection bar's "All" actions act on.
    pub(crate) fn all_member_paths(&self) -> Vec<PathBuf> {
        self.member_paths(0..self.visible.len())
    }

    /// The photos behind `cells`, a grouped cell expanded to every member
    /// still in the folder.
    fn member_paths(&self, cells: impl IntoIterator<Item = usize>) -> Vec<PathBuf> {
        let Some(pl) = self.playlist.as_ref() else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for p in cells {
            match self.group_at(p) {
                Some((_, g)) => paths.extend(self.present_member_paths(g)),
                None => paths.extend(
                    self.visible
                        .get(p)
                        .and_then(|&i| pl.entry(i))
                        .map(Path::to_path_buf),
                ),
            }
        }
        paths
    }

    pub(super) fn present_member_paths(
        &self,
        group: &crate::persist::groups::Group,
    ) -> Vec<PathBuf> {
        let Some(pl) = self.playlist.as_ref() else {
            return Vec::new();
        };
        group
            .members()
            .iter()
            .filter_map(|m| pl.index_of(m).and_then(|i| pl.entry(i)))
            .map(Path::to_path_buf)
            .collect()
    }

    pub(super) fn selected_cells(&self) -> Vec<usize> {
        if self.selected.is_empty() {
            self.sel.into_iter().collect()
        } else {
            self.selected.iter().copied().collect()
        }
    }

    /// `selected_paths().len()` without building the list.
    pub(crate) fn selection_count(&self) -> usize {
        if self.selected.is_empty() {
            if self.sel.is_some() {
                1
            } else {
                usize::from(self.mode == ViewMode::Loupe && self.want.is_some())
            }
        } else {
            self.selected.len()
        }
    }

    /// Reduce the multi-selection to `sel` alone.
    pub(super) fn collapse_selection(&mut self) {
        self.selected = self.sel.into_iter().collect();
        self.anchor = self.sel;
    }

    /// Expand the stack whose badge cell `pos` carries, or collapse it when
    /// expanded. The cursor follows its photo: a member that a collapse
    /// hides lands on the cover, and a cover that an expand filters out
    /// lands on the stack's first shown member, which then holds the
    /// selection alone.
    pub(super) fn toggle_stack(&mut self, pos: usize) {
        let Some((id, _, expanded)) = self.stack_badge_at(pos) else {
            return;
        };
        let id = id.clone();
        let in_stack = |app: &App, p: usize| app.stack_badge_at(p).is_some_and(|(s, ..)| *s == id);
        let cursor = self
            .sel
            .filter(|&s| in_stack(self, s))
            .and_then(|_| self.selected_index());
        if expanded {
            self.expanded_stacks.remove(&id);
        } else {
            self.expanded_stacks.insert(id.clone());
        }
        self.recompute_visible();
        if cursor.is_some() && self.selected_index() != cursor {
            if let Some(p) = (0..self.visible.len()).find(|&p| in_stack(self, p)) {
                self.select_single(p);
            }
        }
        self.request_redraw();
    }

    pub(super) fn select_single(&mut self, pos: usize) {
        self.sel = Some(pos);
        self.anchor = Some(pos);
        self.selected = BTreeSet::from([pos]);
    }

    /// Cmd-click: toggle `pos`. `sel` moves to the clicked cell, or to the last
    /// remaining member when the cell is deselected.
    pub(super) fn select_toggle(&mut self, pos: usize) {
        if self.selected.remove(&pos) {
            self.sel = self.selected.iter().next_back().copied();
        } else {
            self.selected.insert(pos);
            self.sel = Some(pos);
        }
        self.anchor = self.sel;
    }

    /// Shift-click or Shift-arrow: select from the anchor to `pos`. The anchor
    /// stays put, so repeated Shift-clicks resize the same range.
    pub(super) fn select_range(&mut self, pos: usize) {
        if self.anchor.is_none() {
            self.anchor = self.sel.or(Some(pos));
        }
        let a = self.anchor.unwrap_or(pos);
        self.selected = range_set(a, pos);
        self.sel = Some(pos);
    }

    pub(super) fn select_all(&mut self) {
        let n = self.visible.len();
        if n == 0 {
            return;
        }
        self.selected = (0..n).collect();
        if self.sel.is_none() {
            self.sel = Some(0);
        }
        self.anchor = self.sel;
    }

    /// Cmd+D. The Loupe keeps its photo under the cursor.
    pub(super) fn deselect_all(&mut self) {
        self.selected.clear();
        self.anchor = None;
        if self.mode == ViewMode::Grid {
            self.sel = None;
        }
        self.request_redraw();
    }

    /// Shift+arrow in the grid.
    fn extend_grid(&mut self, dx: isize, dy: isize) {
        if self.visible.is_empty() {
            return;
        }
        let from = self.sel.unwrap_or(0);
        if self.anchor.is_none() {
            self.anchor = Some(from);
        }
        let pos = navigation::grid_move(from, self.visible.len(), self.grid_cols, dx, dy);
        self.select_range(pos);
        self.request_redraw();
    }

    /// Shift+arrow in the filmstrip: grow or shrink the range by one photo.
    fn extend_strip(&mut self, step: isize) {
        let Some(last) = self.visible.len().checked_sub(1) else {
            return;
        };
        let from = self.sel.unwrap_or(0);
        if self.anchor.is_none() {
            self.anchor = Some(from);
        }
        self.select_range(from.saturating_add_signed(step).min(last));
        self.show_sel();
    }

    /// After the selection changes: in the Loupe, the selection is what's
    /// shown. In the Grid, Enter or double-click opens it.
    pub(super) fn show_sel(&mut self) {
        if self.mode == ViewMode::Loupe {
            self.load_selected();
            self.request_neighbors();
        }
        self.request_redraw();
    }

    pub(crate) fn is_selected(&self, pos: usize) -> bool {
        self.selected.contains(&pos)
    }

    /// Make the selection the loupe's wanted image. Requests the preview, with
    /// the thumbnail as an instant placeholder. Full resolution costs seconds
    /// and hundreds of MB, so it waits until the photo shows larger than its
    /// preview, after a zoom or on a large window (`ensure_full`).
    pub(super) fn load_selected(&mut self) {
        let Some(path) = self.selected_path() else {
            return;
        };
        self.leave_compare_off_group();
        // On wasm32 `app/web.rs` decodes the preview and thumbnail instead.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let px = THUMB_PX;
            let preview_px = self.preview_px();
            let neighbors = self.neighbor_paths();
            if let Some(loader) = &mut self.loader {
                // Drop queued full decodes of photos stepped past.
                let keep = |p: &Path| p == path || neighbors.iter().any(|n| n == p);
                loader.retain_full(keep);
                loader.retain_previews(keep);
                loader.request_preview(path.clone(), preview_px);
                loader.request_thumb(path.clone(), px);
            }
        }
        // A new photo needs its own source size. `on_exif_info` fills it and
        // re-fits if the metadata isn't cached yet.
        if self.want.as_deref() != Some(path.as_path()) {
            self.retry_download(&path);
            self.source_size = self.exif_cache.get(&path).and_then(|m| m.source_size);
            self.clear_group_picks();
        }
        self.want = Some(path);
        self.invalidate_selection();
        self.request_selection_mask();
        self.try_show();
    }

    /// Prepare the previous and next photos at the preview tier so a step
    /// lands sharp. Waits until the current photo's preview is ready:
    /// otherwise all three decode at once, and on 24MP RAW the open went from
    /// ~300ms to ~970ms with the current photo finishing last. The neighbors'
    /// `Preview` decodes also wait for the current photo's full decode, since
    /// the preview lane runs ahead of the full lane.
    ///
    /// On wasm32 `request_web_preview` prefetches the neighbors instead.
    pub(crate) fn request_neighbors(&mut self) {
        // The frame loop calls this in any mode. Outside the Loupe, neighbors
        // mean nothing.
        if self.mode != ViewMode::Loupe || self.visible.len() <= 1 {
            return;
        }
        let target = self.preview_px();
        if self.slideshow_playing() {
            self.request_slide_next(target);
            return;
        }
        let current_ready = match (&self.want, self.loader.as_ref()) {
            (Some(want), Some(loader)) => loader.get_preview(want, target).is_some(),
            _ => false,
        };
        if !current_ready {
            return;
        }
        let paths = self.neighbor_paths();
        // On a screen that shows a fitted photo larger than its preview,
        // stepping would land on a soft preview, so prefetch the neighbors'
        // full decodes too. Only once the current photo's own full decode has
        // landed, so they never compete with it, and only when the full tier
        // holds all three by their sizes, else they would evict one another
        // and decode again. The web build keeps one.
        #[cfg(not(target_arch = "wasm32"))]
        let fulls = self.full_wanted_at_fit()
            && match (&self.want, self.loader.as_ref()) {
                (Some(want), Some(loader)) => {
                    let sized: Vec<_> = paths
                        .iter()
                        .map(|p| {
                            let size = self.exif_cache.get(p).and_then(|m| m.source_size);
                            (p.clone(), size)
                        })
                        .collect();
                    loader.neighbor_fulls_fit(want, &sized)
                }
                _ => false,
            };
        let full_running = match (&self.want, self.loader.as_ref()) {
            (Some(want), Some(loader)) => loader.full_inflight(want),
            _ => false,
        };
        if let Some(loader) = &mut self.loader {
            for p in paths {
                #[cfg(not(target_arch = "wasm32"))]
                if fulls {
                    loader.request_full(p.clone());
                }
                if full_running {
                    loader.prefetch_preview(p, target);
                } else {
                    loader.request_preview(p, target);
                }
            }
        }
    }

    /// Loads the photo a slide show takes next, at the decode the show
    /// waits for, once the photo on screen has its own, so the two never
    /// compete. On wasm32 `request_web_preview` loads it instead.
    fn request_slide_next(&mut self, target: u32) {
        use super::fullscreen::SlideDecode;
        let current = self.want.as_deref().map(|w| self.slide_decode(w));
        if current == Some(SlideDecode::Pending) {
            return;
        }
        let Some(next) = self.neighbor_paths().into_iter().next() else {
            return;
        };
        let full = self.slide_needs_full(&next);
        // When the next photo's full decode won't fit beside the one on
        // screen, which the GPU already holds, it decodes into that one's
        // memory instead.
        #[cfg(not(target_arch = "wasm32"))]
        let reuse = match (&self.want, self.loader.as_ref()) {
            (Some(want), Some(loader)) if full && self.shown.is_full_of(want) => {
                let size = self.exif_cache.get(&next).and_then(|m| m.source_size);
                (!loader.neighbor_fulls_fit(want, &[(next.clone(), size)])).then(|| want.clone())
            }
            _ => None,
        };
        if let Some(loader) = &mut self.loader {
            loader.request_preview(next.clone(), target);
            #[cfg(not(target_arch = "wasm32"))]
            match reuse {
                Some(shown) => loader.request_full_reusing(next, &shown),
                None if full => loader.request_full(next),
                None => {}
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = full;
    }

    /// The previous and next photos around the selection, wrapping, or in a
    /// slide show the one it takes next.
    pub(super) fn neighbor_paths(&self) -> Vec<PathBuf> {
        let n = self.visible.len();
        let Some(cur) = self.sel.filter(|_| n > 1) else {
            return Vec::new();
        };
        // A slide show only goes forward, to the photo it takes next.
        let positions = if self.slideshow_playing() {
            self.slideshow_next_pos().into_iter().collect()
        } else {
            vec![(cur + n - 1) % n, (cur + 1) % n]
        };
        positions
            .iter()
            .filter_map(|&p| self.visible.get(p).copied())
            .filter_map(|i| self.playlist.as_ref().and_then(|pl| pl.entry(i)))
            .map(|p| p.to_path_buf())
            .collect()
    }

    /// Wheel over the filmstrip steps through photos, since egui doesn't pan a
    /// horizontal `ScrollArea` with a vertical wheel. `delta` is this frame's
    /// wheel delta (positive is up or left). It accumulates across frames so
    /// small trackpad deltas still add up to a step.
    pub(super) fn scroll_filmstrip(&mut self, delta: f32) {
        const STEP_PX: f32 = 30.0;
        self.filmstrip_scroll_accum += delta;
        while self.filmstrip_scroll_accum >= STEP_PX {
            self.step_loupe(false);
            self.filmstrip_scroll_accum -= STEP_PX;
        }
        while self.filmstrip_scroll_accum <= -STEP_PX {
            self.step_loupe(true);
            self.filmstrip_scroll_accum += STEP_PX;
        }
    }

    pub(super) fn step_loupe(&mut self, forward: bool) {
        if self.visible.is_empty() {
            return;
        }
        let n = self.visible.len();
        let cur = self.sel.or_else(|| self.want_cell()).unwrap_or(0);
        self.show_in_loupe(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
    }

    /// Selects the photo at Grid position `pos` and loads it into the Loupe.
    pub(super) fn show_in_loupe(&mut self, pos: usize) {
        self.sel = Some(pos);
        self.collapse_selection();
        self.load_selected();
        self.request_neighbors();
        self.request_redraw();
    }

    /// Move the grid selection by (dx, dy) cells. With no selection, the first
    /// press lands on the first cell.
    pub(super) fn move_grid(&mut self, dx: isize, dy: isize) {
        if self.visible.is_empty() {
            return;
        }
        self.sel = Some(match self.sel {
            None => 0,
            Some(s) => navigation::grid_move(s, self.visible.len(), self.grid_cols, dx, dy),
        });
        self.collapse_selection();
        self.request_redraw();
    }

    /// Enter from Folders: focus the Grid and select its first image. Focus
    /// moves even when the grid is empty, so Escape can return to Folders.
    fn focus_grid_first(&mut self) {
        self.focus = Region::Grid;
        self.focus_level = FocusLevel::Selected;
        self.on_focus_changed();
        if !self.visible.is_empty() {
            self.sel = Some(0);
            self.collapse_selection();
        }
        self.request_redraw();
    }

    /// Open the Loupe on the selection. Does nothing when nothing is
    /// selected. A collapsed stack with no representative opens in Compare,
    /// to choose one; any other photo opens in Edit.
    pub(super) fn enter_loupe(&mut self) {
        if self.selected_path().is_none() {
            return;
        }
        // A new Loupe starts with its chrome, even before a frame has seen
        // the last one leave.
        if self.mode != ViewMode::Loupe {
            self.exit_fullscreen(fullscreen::Leave::App);
        }
        let compare =
            self.mode == ViewMode::Grid && self.sel.is_some_and(|pos| self.opens_in_compare(pos));
        self.mode = ViewMode::Loupe;
        self.develop_open = true;
        self.compare = false;
        if let Some(path) = self.selected_path() {
            self.retry_download(&path);
        }
        self.load_selected();
        if compare {
            self.click_rail(super::RailItem::GroupCompare);
        }
        self.request_neighbors();
        self.normalize_focus();
        self.request_redraw();
    }

    /// Crop, Masks and Compare stay in the Loupe, so leaving it ends them and
    /// Develop comes back on Sliders.
    pub(super) fn enter_grid(&mut self) {
        self.exit_fullscreen(fullscreen::Leave::App);
        if self.mode != ViewMode::Grid {
            if self.develop_tab != DevelopTab::Sliders {
                self.set_develop_tab(DevelopTab::Sliders);
            }
            if self.group_view() == GroupView::Compare {
                self.set_group_view(GroupView::Edit);
            }
            self.mode = ViewMode::Grid;
            self.update_window_title();
            self.normalize_focus();
            self.request_redraw();
        }
    }

    /// The Grid's Develop page edits the selection, so it loads the
    /// selection whenever that moves. Checked every frame, as the Grid has
    /// several ways to select.
    pub(super) fn grid_develop_needs_load(&self) -> bool {
        self.mode == ViewMode::Grid
            && self.develop_page_shown().is_some()
            && self
                .selected_path()
                .is_some_and(|p| self.want.as_ref() != Some(&p))
    }

    pub(crate) fn info_open(&self) -> bool {
        self.side_page == SidePage::Info
    }

    pub(crate) fn presets_page_open(&self) -> bool {
        self.side_page == SidePage::Presets
    }

    /// The focused photo, when something on screen shows its metadata and it
    /// is not cached yet: the Loupe's info bar, or the Info page.
    pub(super) fn metadata_to_read(&self) -> Option<PathBuf> {
        let shown = match self.mode {
            ViewMode::Loupe => true,
            ViewMode::Grid => self.info_open(),
        };
        let path = self.selected_path().filter(|_| shown)?;
        let read = self.exif_cache.contains_key(&path) || crate::apple_photos::is_stub(&path);
        (!read).then_some(path)
    }

    /// The folder tree. The Loupe gives its width to the photo.
    pub(crate) fn left_panel_visible(&self) -> bool {
        self.mode == ViewMode::Grid
    }

    /// Develop gives way to the Compare pane while it is open.
    pub(crate) fn develop_visible(&self) -> bool {
        self.develop_open && self.group_view() == GroupView::Edit
    }

    /// Loupe only, and not full screen.
    pub(crate) fn filmstrip_visible(&self) -> bool {
        !self.fullscreen_shown()
    }

    pub(crate) fn metadata_panel_visible(&self) -> bool {
        !self.fullscreen_shown()
    }

    /// Whether region `r` can take keyboard focus in the current mode.
    pub(super) fn region_available(&self, r: Region) -> bool {
        match r {
            Region::Toolbar => self.mode != ViewMode::Loupe,
            Region::Grid => self.mode == ViewMode::Grid,
            Region::Detail => self.mode == ViewMode::Loupe,
            Region::Filmstrip => self.mode == ViewMode::Loupe && self.filmstrip_visible(),
            Region::Folders => self.left_panel_visible(),
            Region::Develop => self.mode == ViewMode::Loupe && self.develop_page_shown().is_some(),
        }
    }

    /// After a mode switch, move focus off an unavailable region to the mode's
    /// main region (Grid, or Detail in the Loupe), at `Selected`.
    pub(super) fn normalize_focus(&mut self) {
        if !self.region_available(self.main_focus) {
            self.main_focus = match self.mode {
                ViewMode::Grid => Region::Grid,
                ViewMode::Loupe => Region::Detail,
            };
        }
        if self.region_available(self.focus) {
            return;
        }
        self.focus = match self.mode {
            ViewMode::Grid => Region::Grid,
            ViewMode::Loupe => Region::Detail,
        };
        self.focus_level = FocusLevel::Selected;
        self.on_focus_changed();
    }

    /// F6: step around the ring `[main_focus, Toolbar, Filmstrip]`, skipping
    /// unavailable regions. Always lands at `Selected`.
    pub(super) fn cycle_region(&mut self, backward: bool) {
        let main = if self.region_available(self.main_focus) {
            self.main_focus
        } else {
            match self.mode {
                ViewMode::Grid => Region::Grid,
                ViewMode::Loupe => Region::Detail,
            }
        };
        let ring = [main, Region::Toolbar, Region::Filmstrip];
        let n = ring.len();
        let cur = ring.iter().position(|&r| r == self.focus).unwrap_or(0);
        let mut i = cur;
        for _ in 0..n {
            i = if backward {
                (i + n - 1) % n
            } else {
                (i + 1) % n
            };
            if i == 0 || self.region_available(ring[i]) {
                self.focus = ring[i];
                self.focus_level = FocusLevel::Selected;
                self.on_focus_changed();
                self.request_redraw();
                return;
            }
        }
    }

    /// F6 while a region is entered. Moves the Toolbar's control cursor;
    /// elsewhere it cycles regions as usual.
    pub(super) fn cycle_control(&mut self, backward: bool) {
        if self.focus == Region::Toolbar {
            self.toolbar_move(if backward { -1 } else { 1 });
            return;
        }
        self.cycle_region(backward);
    }

    /// Run on every focus change. Resets the Develop and Toolbar cursors to
    /// their first control, and records `main_focus` for a main-chain region.
    pub(super) fn on_focus_changed(&mut self) {
        if !CHROME_ORDER.contains(&self.focus) {
            self.main_focus = self.focus;
        }
        match self.focus {
            Region::Develop => self.develop_focus = 0,
            Region::Toolbar => self.toolbar_focus = 0,
            _ => {}
        }
    }

    pub(super) fn set_focus(&mut self, focus: Region, level: FocusLevel) {
        self.focus = focus;
        self.focus_level = level;
        self.on_focus_changed();
    }

    /// The tree's visible rows, top to bottom.
    pub(super) fn visible_tree(&self) -> Vec<PathBuf> {
        let is_expanded = |p: &Path| self.expanded.contains(p);
        let children = |p: &Path| self.subdirs.get(p).cloned().unwrap_or_default();
        self.catalog
            .folders()
            .iter()
            .flat_map(|root| flatten_visible_tree(root, &is_expanded, &children))
            .collect()
    }

    /// Load `dir` into the grid without changing expansion. On wasm32 this
    /// waits for `dir`'s listing first.
    fn nav_to_folder(&mut self, dir: PathBuf) {
        #[cfg(not(target_arch = "wasm32"))]
        self.load_folder(dir);
        #[cfg(target_arch = "wasm32")]
        {
            if !self.subdirs.contains_key(&dir) {
                self.defer_web_nav(crate::app::WebPendingNav::Load(dir.clone()));
                self.request_dir_listing(&dir);
                self.request_redraw();
                return;
            }
            self.apply_web_load_folder(dir);
        }
    }

    /// Up/Down in the tree: move `delta` rows and load that folder.
    pub(super) fn folder_move(&mut self, delta: isize) {
        #[cfg(target_arch = "wasm32")]
        self.supersede_web_pending_nav();
        let tree = self.visible_tree();
        if tree.is_empty() {
            return;
        }
        let cur = self
            .folder_sel
            .as_ref()
            .and_then(|c| tree.iter().position(|p| p == c))
            .unwrap_or(0);
        let next = (cur as isize + delta).clamp(0, tree.len() as isize - 1) as usize;
        if self.folder_sel.as_deref() != Some(tree[next].as_path()) {
            self.nav_to_folder(tree[next].clone());
        }
    }

    /// Right arrow in the tree: expand the folder, or load its first child if
    /// already expanded.
    fn folder_expand(&mut self) {
        let Some(cur) = self.folder_sel.clone() else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        self.supersede_web_pending_nav();
        let expanding = !self.expanded.contains(&cur);
        #[cfg(target_arch = "wasm32")]
        {
            self.ensure_subdirs(&cur);
            if !self.subdirs.contains_key(&cur) {
                // The listing just started. The next press expands.
                return;
            }
            if expanding {
                self.rescan_children(&cur);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if expanding {
            self.rescan_children(&cur);
        } else {
            self.ensure_subdirs(&cur);
        }
        if self.subdirs(&cur).is_empty() {
            return;
        }
        if expanding {
            self.expanded.insert(cur);
            self.request_redraw();
        } else if let Some(first) = self.subdirs(&cur).first().cloned() {
            self.nav_to_folder(first);
        }
    }

    /// Chevron click: open or close `path` in the tree, leaving the grid as
    /// it is. Opening reads its subfolders afresh.
    pub(super) fn toggle_folder(&mut self, path: PathBuf) {
        if self.expanded.remove(&path) {
            self.request_redraw();
            return;
        }
        if self.is_missing_root(&path) {
            return;
        }
        self.rescan_children(&path);
        if !self.subdirs(&path).is_empty() {
            self.expanded.insert(path);
        }
        self.request_redraw();
    }

    /// Left arrow in the tree: collapse the folder, or load its parent if
    /// already collapsed. Stops at a root.
    pub(super) fn folder_collapse(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.supersede_web_pending_nav();
        let Some(cur) = self.folder_sel.clone() else {
            return;
        };
        if self.expanded.contains(&cur) {
            self.expanded.remove(&cur);
            self.request_redraw();
        } else if !self.catalog.folders().contains(&cur) {
            if let Some(parent) = cur.parent() {
                self.nav_to_folder(parent.to_path_buf());
            }
        }
    }

    fn folder_enter(&mut self) {
        let Some(sel) = self.folder_sel.clone() else {
            return;
        };
        self.open_folder(sel);
    }

    /// Folder-name click or Enter: open the folder in the tree if it is closed
    /// (reading its subfolders afresh) and load it into the grid.
    pub(super) fn open_folder(&mut self, path: PathBuf) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // A root on an unplugged drive stays listed but can't open.
            if self.catalog.folders().contains(&path) {
                if !self.gain_access(&path) {
                    self.missing_roots.insert(path);
                    self.request_redraw();
                    return;
                }
                self.missing_roots.remove(&path);
            }
            if self.expanded.contains(&path) {
                self.ensure_subdirs(&path);
            } else {
                self.rescan_children(&path);
            }
            if self.subdirs(&path).is_empty() {
                self.expanded.remove(&path);
            } else {
                self.expanded.insert(path.clone());
            }
            self.load_folder(path);
            self.mode = ViewMode::Grid;
            self.update_window_title();
            self.normalize_focus();
            self.request_redraw();
        }
        #[cfg(target_arch = "wasm32")]
        {
            // A catalog root this browser keeps no handle for can't open;
            // only picking it again can.
            if self.missing_roots.contains(&path) {
                return;
            }
            self.supersede_web_pending_nav();
            if !self.subdirs.contains_key(&path) {
                self.defer_web_nav(crate::app::WebPendingNav::Open(path.clone()));
                self.request_dir_listing(&path);
                self.request_redraw();
                return;
            }
            if !self.expanded.contains(&path) {
                self.rescan_children(&path);
            }
            self.apply_web_open_folder(path);
        }
    }

    fn nav_left(&mut self) {
        match self.focus {
            Region::Folders => self.folder_collapse(),
            Region::Grid => self.move_grid(-1, 0),
            Region::Detail => self.step_loupe(false),
            Region::Filmstrip => self.step_loupe(false),
            Region::Develop => self.develop_adjust(-1),
            Region::Toolbar => {}
        }
    }

    fn nav_right(&mut self) {
        match self.focus {
            Region::Folders => self.folder_expand(),
            Region::Grid => self.move_grid(1, 0),
            Region::Detail => self.step_loupe(true),
            Region::Filmstrip => self.step_loupe(true),
            Region::Develop => self.develop_adjust(1),
            Region::Toolbar => {}
        }
    }

    fn nav_up(&mut self) {
        match self.focus {
            Region::Folders => self.folder_move(-1),
            Region::Grid => self.move_grid(0, -1),
            Region::Detail => self.zoom_by(1.1),
            Region::Filmstrip => self.step_loupe(false),
            Region::Develop => self.develop_move(-1),
            Region::Toolbar => {}
        }
    }

    fn nav_down(&mut self) {
        match self.focus {
            Region::Folders => self.folder_move(1),
            Region::Grid => self.move_grid(0, 1),
            Region::Detail => self.zoom_by(1.0 / 1.1),
            Region::Filmstrip => self.step_loupe(true),
            Region::Develop => self.develop_move(1),
            Region::Toolbar => {}
        }
    }

    /// Enter: go one step deeper in the main chain (Folders > Grid > Detail >
    /// Develop). In the Toolbar, the first Enter enters and the second
    /// activates the control. In the Filmstrip, it returns to the main region.
    pub(super) fn nav_enter(&mut self) {
        match self.focus {
            Region::Folders => {
                self.folder_enter();
                if self.mode == ViewMode::Grid {
                    self.focus_grid_first();
                }
            }
            Region::Grid => {
                self.enter_loupe();
                if self.mode == ViewMode::Loupe {
                    self.focus = Region::Detail;
                    self.focus_level = FocusLevel::Selected;
                    self.on_focus_changed();
                    self.request_redraw();
                }
            }
            Region::Detail if self.region_available(Region::Develop) => {
                self.focus = Region::Develop;
                self.focus_level = FocusLevel::Entered;
                self.on_focus_changed(); // seeds develop_focus = 0
                self.request_redraw();
            }
            Region::Filmstrip => {
                self.focus = self.main_focus;
                self.focus_level = FocusLevel::Selected;
                self.on_focus_changed();
                self.request_redraw();
            }
            Region::Toolbar => {
                if self.focus_level == FocusLevel::Selected {
                    self.focus_level = FocusLevel::Entered;
                    self.on_focus_changed(); // seeds toolbar_focus = 0
                    self.request_redraw();
                } else {
                    self.activate_toolbar_focus();
                }
            }
            Region::Detail | Region::Develop => {}
        }
    }

    /// Route an arrow key to the focused region. Arrows enter every region but
    /// the Grid, so one Escape still leaves the Grid.
    pub(super) fn nav_arrow(&mut self, dx: isize, dy: isize, shift: bool) {
        if self.focus != Region::Grid {
            self.focus_level = FocusLevel::Entered;
        }
        if shift && self.focus == Region::Grid {
            self.extend_grid(dx, dy);
            return;
        }
        if shift && self.focus == Region::Filmstrip {
            self.extend_strip(dx + dy);
            return;
        }
        match (dx, dy) {
            (-1, 0) => self.nav_left(),
            (1, 0) => self.nav_right(),
            (0, -1) => self.nav_up(),
            _ => self.nav_down(),
        }
    }

    pub(super) fn develop_move(&mut self, delta: isize) {
        // The cursor walks the sliders, so show them.
        self.set_develop_tab(DevelopTab::Sliders);
        let view = self.slider_view();
        for _ in 0..delta.unsigned_abs() {
            match self.next_shown_slider(view, delta < 0) {
                Some(next) => self.develop_focus = next,
                None => break,
            }
        }
        self.request_redraw();
    }

    /// The nearest shown slider after the cursor, or before it when
    /// `back`.
    fn next_shown_slider(&self, view: develop::SliderView, back: bool) -> Option<usize> {
        let shown = |i: &usize| develop::SLIDERS.get(*i).is_some_and(|s| s.shown(view));
        let i = self.develop_focus;
        if back {
            (0..i).rev().find(shown)
        } else {
            (i + 1..develop::SLIDERS.len()).find(shown)
        }
    }

    /// Move a cursor left on a row that has since hidden, such as the mixer
    /// after B&W turns on, to the next row that shows, or the one before.
    /// Returns whether it moved.
    fn home_develop_focus(&mut self) -> bool {
        let view = self.slider_view();
        if develop::SLIDERS
            .get(self.develop_focus)
            .is_none_or(|s| s.shown(view))
        {
            return false;
        }
        match self
            .next_shown_slider(view, false)
            .or_else(|| self.next_shown_slider(view, true))
        {
            Some(i) => {
                self.develop_focus = i;
                self.request_redraw();
                true
            }
            None => false,
        }
    }

    /// Fold `section` shut, or open it again. A cursor in a section that
    /// folds shut moves to the next row that shows.
    pub(super) fn toggle_section(&mut self, section: develop::Section) {
        self.collapsed_sections = self.collapsed_sections.toggled(section);
        self.home_develop_focus();
        self.request_redraw();
    }

    /// Show the Color Mixer's `axis`. A cursor on one of its sliders moves
    /// to the same band on the new axis, so it stays on a row that shows.
    pub(super) fn set_mixer_axis(&mut self, axis: develop::ColorAxis) {
        self.mixer_axis = axis;
        if let Some(develop::SliderId::Mix(_, band)) = self.focused_slider() {
            self.focus_slider(develop::SliderId::Mix(axis, band));
        }
        self.request_redraw();
    }

    /// Show the sliders of Color Grading's `zone` wheel. A cursor on one of
    /// them moves to the same slider of the new wheel.
    pub(super) fn set_grade_zone(&mut self, zone: develop::Zone) {
        self.grade_zone = zone;
        if let Some(develop::SliderId::Grade(_, axis)) = self.focused_slider() {
            self.focus_slider(develop::SliderId::Grade(zone, axis));
        }
        self.request_redraw();
    }

    fn focused_slider(&self) -> Option<develop::SliderId> {
        develop::SLIDERS.get(self.develop_focus).map(|s| s.id)
    }

    fn focus_slider(&mut self, id: develop::SliderId) {
        if let Some(i) = develop::SLIDERS.iter().position(|s| s.id == id) {
            self.develop_focus = i;
        }
    }

    /// How many controls the F6 cursor walks in the Grid toolbar,
    /// taken from the list the toolbar row is drawn from.
    pub(crate) const TOOLBAR_CONTROLS: usize = ToolbarControl::DRAWN;

    pub(super) fn toolbar_move(&mut self, delta: isize) {
        let n = Self::TOOLBAR_CONTROLS as isize;
        self.toolbar_focus = (self.toolbar_focus as isize + delta).rem_euclid(n) as usize;
        self.request_redraw();
    }

    /// Run the focused toolbar control's click action.
    fn activate_toolbar_focus(&mut self) {
        let Some(control) = ToolbarControl::drawn().nth(self.toolbar_focus) else {
            return;
        };
        let action = control.action(self);
        self.apply_ui_actions(vec![action]);
    }

    /// Put the keyboard cursor on toolbar control `idx`, for `ui::toolbar`'s
    /// cursor test.
    #[cfg(test)]
    pub(crate) fn focus_toolbar_control(&mut self, idx: usize) {
        self.set_focus(Region::Toolbar, FocusLevel::Entered);
        self.toolbar_focus = idx;
    }

    /// Nudge the focused Develop slider one step in direction `dir` (-1 or +1).
    /// A cursor on a hidden row first moves to one that shows, and that
    /// keypress changes nothing, so a nudge never lands on a slider the
    /// person didn't see focused.
    pub(super) fn develop_adjust(&mut self, dir: isize) {
        if self.read_only() {
            self.refuse_edit(false);
            return;
        }
        self.set_develop_tab(DevelopTab::Sliders);
        if self.home_develop_focus() {
            return;
        }
        if self.develop_scope() == DevelopScope::Many {
            let step = if dir < 0 {
                SliderStep::Down
            } else {
                SliderStep::Up
            };
            self.step_slider(self.develop_focus, step);
            return;
        }
        let Some(slider) = develop::SLIDERS.get(self.develop_focus) else {
            return;
        };
        let mut adj = self.current_adjustments();
        let field = (slider.field)(&mut adj);
        *field = slider.stepped(*field, dir as f32);
        self.apply_adjustments(adj);
    }
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use super::*;
    use crate::app::test_support::{folder_app, wait_for_folder_store};
    use crate::navigation::Cmp;
    use crate::persist::groups::Group;

    pub(in crate::app) fn cells(app: &App) -> Vec<usize> {
        app.visible.clone()
    }

    fn name(app: &App, idx: usize) -> std::ffi::OsString {
        let pl = app.playlist.as_ref().unwrap();
        pl.entry(idx).unwrap().file_name().unwrap().to_os_string()
    }

    pub(in crate::app) fn group_photos(app: &mut App, members: &[usize], rep: usize) {
        let names = members.iter().map(|&i| name(app, i)).collect();
        let group = Group::new(names, Some(name(app, rep))).unwrap();
        let groups = app
            .folder_store
            .groups()
            .expect("the folder's groups loaded");
        let writes = groups.create(group, std::time::SystemTime::now());
        app.folder_store.apply_group_writes(writes).unwrap();
        app.recompute_visible();
    }

    fn folder_with_saved_group(tag: &str, n: usize, members: &[usize], rep: usize) -> PathBuf {
        let (mut app, dir, _) = folder_app(tag, n);
        group_photos(&mut app, members, rep);
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        dir
    }

    /// Opening one photo under a filter that hides it (before its sidecar
    /// has even loaded) keeps that photo in the Loupe, not the first cell.
    #[test]
    fn opening_a_photo_a_filter_hides_stays_on_that_photo() {
        let (dir, paths) = crate::app::test_support::folder_of(
            "open-hidden",
            &["a.jpg".into(), "b.jpg".into(), "c.jpg".into()],
        );
        let mut app = App::new(None);
        app.filter = Some((Cmp::Gte, 3));
        app.open(paths[1].clone());
        assert_eq!(app.selected_path().as_deref(), Some(paths[1].as_path()));

        // The sidecars land and the filter is applied again.
        app.recompute_visible();
        app.resync_loupe_selection();
        assert_eq!(app.selected_path().as_deref(), Some(paths[1].as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_group_collapses_to_its_representative() {
        let (mut app, dir, _) = folder_app("nav-collapse", 6);
        group_photos(&mut app, &[1, 2, 3], 2);
        assert_eq!(cells(&app), vec![0, 2, 4, 5]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_collapsed_stack_shows_when_any_member_passes_the_filter() {
        let (mut app, dir, paths) = folder_app("nav-filter", 7);
        group_photos(&mut app, &[1, 2], 1);
        group_photos(&mut app, &[3, 4], 4);
        group_photos(&mut app, &[5, 6], 5);
        app.ratings.insert(paths[2].clone(), 5);
        app.ratings.insert(paths[4].clone(), 4);
        app.set_filter(Some((Cmp::Gte, 3)));
        assert_eq!(
            cells(&app),
            vec![1, 4],
            "photo 1 fails but its member 2 passes; no member of 5 and 6 passes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selection_survives_a_collapse() {
        let (mut app, dir, _) = folder_app("nav-sel", 8);
        app.selected = BTreeSet::from([0, 1, 3, 5]);
        app.anchor = Some(3);
        app.sel = Some(5);
        group_photos(&mut app, &[1, 2, 3], 2);
        assert_eq!(cells(&app), vec![0, 2, 4, 5, 6, 7]);
        assert_eq!(app.selected, BTreeSet::from([0, 1, 3]));
        assert_eq!(app.anchor, Some(1), "the anchor lands on its group's cell");
        assert_eq!(app.sel, Some(3), "the cursor stays on photo 5");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_landing_after_first_paint_collapse_the_grid() {
        let dir = folder_with_saved_group("nav-late", 6, &[1, 2, 3], 1);
        let mut app = App::new(None);
        app.load_playlist(Playlist::from_dir(&dir), dir.clone());
        assert_eq!(cells(&app), vec![0, 1, 2, 3, 4, 5], "no groups yet");
        app.select_single(4);
        wait_for_folder_store(&mut app);
        assert_eq!(cells(&app), vec![0, 1, 4, 5]);
        assert_eq!(app.sel, Some(2), "the cursor stays on photo 4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_loupe_keeps_a_hidden_member_on_screen_when_groups_load() {
        let dir = folder_with_saved_group("nav-hidden", 5, &[1, 2, 3], 1);
        let opened = dir.join("2.jpg");
        let mut app = App::new(None);
        app.open(opened.clone());
        wait_for_folder_store(&mut app);
        assert_eq!(cells(&app), vec![0, 1, 4]);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.sel, None);
        assert_eq!(app.want.as_deref(), Some(opened.as_path()));
        assert_eq!(app.selected_path().as_deref(), Some(opened.as_path()));
        assert_eq!(
            app.selected_paths(),
            vec![opened.clone()],
            "Delete and Export act on the photo on screen, not its group's cover"
        );
        assert_eq!(app.selection_count(), 1);

        app.step_loupe(true);
        assert_eq!(app.want, Some(dir.join("4.jpg")), "one step past the group");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stepping_the_loupe_across_a_group_costs_one_step() {
        let (mut app, dir, paths) = folder_app("nav-step", 6);
        group_photos(&mut app, &[1, 2, 3], 1);
        app.select_single(0);
        app.enter_loupe();
        app.step_loupe(true);
        assert_eq!(app.want.as_ref(), Some(&paths[1]));
        app.step_loupe(true);
        assert_eq!(app.want.as_ref(), Some(&paths[4]));
        app.step_loupe(false);
        assert_eq!(app.want.as_ref(), Some(&paths[1]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_passing_member_keeps_its_filtered_out_cover_on_screen() {
        let (mut app, dir, paths) = folder_app("nav-gone", 4);
        group_photos(&mut app, &[1, 2], 1);
        assert_eq!(app.place_of(2), Place::Hidden(1));
        assert_eq!(app.place_of(1), Place::Cell(1));
        app.ratings.insert(paths[2].clone(), 5);
        app.set_filter(Some((Cmp::Gte, 3)));
        assert_eq!(app.place_of(2), Place::Hidden(0));
        assert_eq!(app.place_of(1), Place::Cell(0));
        assert_eq!(app.shown_photos(), 1, "only the passing member counts");
        app.set_filter(Some((Cmp::Gte, 6)));
        assert_eq!(app.place_of(2), Place::Gone);
        assert_eq!(app.place_of(1), Place::Gone);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expanded_stack_shows_each_member_as_a_single_with_a_badge() {
        let (mut app, dir, _) = folder_app("nav-expand", 6);
        group_photos(&mut app, &[1, 2, 3], 2);
        assert_eq!(
            app.stack_badge_at(1).map(|(_, n, e)| (n, e)),
            Some((3, false))
        );
        app.toggle_stack(1);
        assert_eq!(cells(&app), vec![0, 1, 2, 3, 4, 5]);
        for p in 1..=3 {
            assert!(app.group_at(p).is_none(), "cell {p} acts as one photo");
            assert_eq!(
                app.stack_badge_at(p).map(|(_, n, e)| (n, e)),
                Some((3, true))
            );
        }
        assert!(app.stack_badge_at(0).is_none());
        app.toggle_stack(3);
        assert_eq!(
            cells(&app),
            vec![0, 2, 4, 5],
            "any member's badge collapses it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collapsing_from_a_member_moves_the_cursor_to_the_cover() {
        let (mut app, dir, _) = folder_app("nav-collapse-cursor", 6);
        group_photos(&mut app, &[1, 2, 3], 2);
        app.toggle_stack(1);
        app.select_single(3);
        app.toggle_stack(3);
        assert_eq!(
            app.sel,
            Some(1),
            "photo 3 is hidden, so its cover 2 holds the cursor"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expanded_stack_under_a_filter_shows_only_its_passing_members() {
        let (mut app, dir, paths) = folder_app("nav-expand-filter", 5);
        group_photos(&mut app, &[1, 2, 3], 1);
        app.ratings.insert(paths[2].clone(), 5);
        app.ratings.insert(paths[3].clone(), 4);
        app.set_filter(Some((Cmp::Gte, 4)));
        assert_eq!(
            cells(&app),
            vec![1],
            "the failing cover stands for the stack"
        );
        assert_eq!(
            app.stack_badge_at(0).map(|(_, n, _)| n),
            Some(3),
            "the full size"
        );
        app.select_single(0);
        app.toggle_stack(0);
        assert_eq!(cells(&app), vec![2, 3]);
        assert_eq!(
            app.sel,
            Some(0),
            "the cover is filtered out, so its first member"
        );
        assert_eq!(
            app.selected,
            BTreeSet::from([0]),
            "which holds the selection"
        );
        assert_eq!(
            app.stack_badge_at(1).map(|(_, n, e)| (n, e)),
            Some((3, true))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expanding_past_a_filtered_out_cover_moves_the_cursor_into_the_stack() {
        let (mut app, dir, paths) = folder_app("nav-expand-cursor", 5);
        group_photos(&mut app, &[1, 3], 3);
        for i in [0, 1, 2, 4] {
            app.ratings.insert(paths[i].clone(), 5);
        }
        app.set_filter(Some((Cmp::Gte, 4)));
        assert_eq!(cells(&app), vec![0, 2, 3, 4]);
        app.select_single(2);
        app.toggle_stack(2);
        assert_eq!(cells(&app), vec![0, 1, 2, 4]);
        assert_eq!(
            app.sel,
            Some(1),
            "on member 1, not the single 2 left in place"
        );
        assert_eq!(app.selected, BTreeSet::from([1]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_another_folder_collapses_every_stack() {
        use crate::app::test_support::load_folder;
        let dir = folder_with_saved_group("nav-expand-reset", 4, &[1, 2], 1);
        let (_, other, _) = folder_app("nav-expand-reset-other", 2);
        let mut app = App::new(None);
        load_folder(&mut app, &dir);
        app.toggle_stack(1);
        assert_eq!(cells(&app), vec![0, 1, 2, 3]);
        load_folder(&mut app, &dir);
        assert_eq!(
            cells(&app),
            vec![0, 1, 2, 3],
            "reloading the same folder keeps it"
        );
        load_folder(&mut app, &other);
        load_folder(&mut app, &dir);
        assert_eq!(cells(&app), vec![0, 1, 3]);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn rating_a_photo_out_of_the_filter_moves_to_its_neighbor() {
        let (mut app, dir, paths) = folder_app("nav-rate", 4);
        for p in &paths {
            app.ratings.insert(p.clone(), 3);
        }
        app.set_filter(Some((Cmp::Gte, 3)));
        app.select_single(1);
        app.set_rating(1);
        assert_eq!(cells(&app), vec![0, 2, 3]);
        assert_eq!(app.selected_path().as_ref(), Some(&paths[2]));
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_group_cell_paints_its_member_count_inside_the_cell() {
        use crate::app::test_support::settled;
        let (mut app, dir, _) = folder_app("nav-pill", 8);
        group_photos(&mut app, &[1, 2, 3, 4, 5, 6], 1);
        let painted = settled(&mut app);
        let cell = app.cell_rect(1).expect("the stack's cell is drawn");
        assert!(
            cell.contains(painted.pos_of("6")),
            "the count sits inside {cell:?}"
        );
        assert_eq!(painted.texts().iter().filter(|t| **t == "6").count(), 1);

        app.select_single(1);
        app.enter_loupe();
        assert!(settled(&mut app).has("6"), "the filmstrip shows the count");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_click_on_the_stack_badge_toggles_the_stack_and_not_the_selection() {
        use crate::app::test_support::{click, settled};
        use crate::ui::UiAction;
        let (mut app, dir, _) = folder_app("nav-badge", 6);
        group_photos(&mut app, &[1, 2, 3], 2);
        let badge = settled(&mut app).pos_of("3");
        let (actions, _) = click(&mut app, badge);
        assert_eq!(actions, vec![UiAction::ToggleStack(1)]);
        app.apply_ui_actions(actions);
        assert_eq!(cells(&app), vec![0, 1, 2, 3, 4, 5]);

        let painted = settled(&mut app);
        let badges = painted.texts().iter().filter(|t| **t == "3").count();
        assert_eq!(badges, 3, "every expanded member carries the full count");
        let (actions, _) = click(&mut app, painted.pos_of("3"));
        assert_eq!(actions, vec![UiAction::ToggleStack(1)]);
        app.apply_ui_actions(actions);
        assert_eq!(cells(&app), vec![0, 2, 4, 5]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Loupe names its folder, and the arrow beside the name goes back to
    /// the Grid.
    #[test]
    fn the_loupe_back_arrow_returns_to_the_grid() {
        use crate::app::test_support::{click, settled};
        use crate::ui::UiAction;

        let dir = std::env::temp_dir().join(format!("lp-nav-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), []).unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap().to_owned();
        let mut app = App::new(None);
        app.open(dir.clone());
        app.sel = Some(0);
        app.enter_loupe();
        assert_eq!(app.mode, ViewMode::Loupe);

        let painted = settled(&mut app);
        assert!(painted.texts().contains(&name.as_str()));
        let (actions, _) = click(&mut app, painted.pos_of("\u{2190}"));
        assert_eq!(actions, vec![UiAction::EnterGrid]);
        app.apply_ui_actions(actions);
        assert_eq!(app.mode, ViewMode::Grid);
        let painted = settled(&mut app);
        assert!(painted.texts().contains(&name.as_str()));
        assert!(!painted.texts().contains(&"\u{2190}"));
    }

    #[test]
    fn keyboard_nudges_follow_the_develop_panel_order() {
        let mut app = App::new(None);
        app.shown = Shown::Preview(PathBuf::from("/nonexistent/a.jpg"), 1024, 1024);
        let order: [fn(&Adjustments) -> f32; 71] = [
            |a| a.temp,
            |a| a.tint,
            |a| a.exposure,
            |a| a.contrast,
            |a| a.highlights,
            |a| a.shadows,
            |a| a.whites,
            |a| a.blacks,
            |a| a.texture,
            |a| a.clarity,
            |a| a.dehaze,
            |a| a.vibrance,
            |a| a.saturation,
            |a| a.mixer.red.hue,
            |a| a.mixer.orange.hue,
            |a| a.mixer.yellow.hue,
            |a| a.mixer.green.hue,
            |a| a.mixer.aqua.hue,
            |a| a.mixer.blue.hue,
            |a| a.mixer.purple.hue,
            |a| a.mixer.magenta.hue,
            |a| a.mixer.red.saturation,
            |a| a.mixer.orange.saturation,
            |a| a.mixer.yellow.saturation,
            |a| a.mixer.green.saturation,
            |a| a.mixer.aqua.saturation,
            |a| a.mixer.blue.saturation,
            |a| a.mixer.purple.saturation,
            |a| a.mixer.magenta.saturation,
            |a| a.mixer.red.luminance,
            |a| a.mixer.orange.luminance,
            |a| a.mixer.yellow.luminance,
            |a| a.mixer.green.luminance,
            |a| a.mixer.aqua.luminance,
            |a| a.mixer.blue.luminance,
            |a| a.mixer.purple.luminance,
            |a| a.mixer.magenta.luminance,
            |a| a.gray_mix.red,
            |a| a.gray_mix.orange,
            |a| a.gray_mix.yellow,
            |a| a.gray_mix.green,
            |a| a.gray_mix.aqua,
            |a| a.gray_mix.blue,
            |a| a.gray_mix.purple,
            |a| a.gray_mix.magenta,
            |a| a.grade.shadows.hue,
            |a| a.grade.shadows.saturation,
            |a| a.grade.shadows.luminance,
            |a| a.grade.midtones.hue,
            |a| a.grade.midtones.saturation,
            |a| a.grade.midtones.luminance,
            |a| a.grade.highlights.hue,
            |a| a.grade.highlights.saturation,
            |a| a.grade.highlights.luminance,
            |a| a.grade.global.hue,
            |a| a.grade.global.saturation,
            |a| a.grade.global.luminance,
            |a| a.grade.blending,
            |a| a.grade.balance,
            |a| a.sharpening.amount,
            |a| a.sharpening.radius,
            |a| a.sharpening.detail,
            |a| a.sharpening.masking,
            |a| a.denoise,
            |a| a.vignette.amount,
            |a| a.vignette.midpoint,
            |a| a.vignette.roundness,
            |a| a.vignette.feather,
            |a| a.grain.amount,
            |a| a.grain.size,
            |a| a.grain.roughness,
        ];
        for (i, read) in order.iter().enumerate() {
            // The mixer shows one axis at a time; show this row's. The B&W
            // mix needs a selected monochrome photo, which this app has
            // none of, so its rows check the table directly.
            match develop::SLIDERS[i].id {
                develop::SliderId::Mix(axis, _) => app.set_mixer_axis(axis),
                develop::SliderId::Grade(zone, _) => app.set_grade_zone(zone),
                develop::SliderId::Gray(_) => {
                    let mut adj = Adjustments::default();
                    *(develop::SLIDERS[i].field)(&mut adj) = 1.0;
                    assert_eq!(read(&adj), 1.0, "slider {i}");
                    continue;
                }
                _ => {}
            }
            app.develop_focus = i;
            let before = read(&app.current_adjustments());
            app.develop_adjust(1);
            let step = crate::develop::SLIDERS[i].step;
            assert!(
                (read(&app.current_adjustments()) - before - step).abs() < 1e-6,
                "slider {i}"
            );
        }
    }

    /// The Loupe has no toolbar, so F6 must not land on one there.
    #[test]
    fn f6_skips_the_toolbar_in_the_loupe() {
        let mut app = App::new(None);
        app.mode = ViewMode::Loupe;
        app.focus = Region::Detail;
        for _ in 0..4 {
            app.cycle_region(false);
            assert_ne!(app.focus, Region::Toolbar);
        }
        app.mode = ViewMode::Grid;
        app.focus = Region::Grid;
        app.cycle_region(false);
        assert_eq!(app.focus, Region::Toolbar);
    }

    /// With `sel` empty in the Loupe, bulk actions must still act on the open
    /// photo, matching `selected_path`.
    #[test]
    fn selection_count_and_paths_fall_back_to_want_when_sel_is_stale_in_loupe() {
        let mut app = App::new(None);
        app.mode = ViewMode::Loupe;
        app.sel = None;
        app.selected.clear();
        app.want = Some(std::path::PathBuf::from("/tmp/does-not-need-to-exist.jpg"));

        assert_eq!(
            app.selection_count(),
            1,
            "the open photo counts as one, even with `sel` stale"
        );
        assert_eq!(
            app.selected_paths(),
            vec![app.want.clone().unwrap()],
            "the open photo must be the one bulk actions act on"
        );
    }

    fn click_strip_cell(app: &mut App, pos: usize, modifiers: egui::Modifiers) {
        use crate::app::test_support::{frame_with_modifiers, settled};
        let _ = settled(app);
        let at = app
            .cell_rect(pos)
            .expect("the strip cell is drawn")
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        };
        let _ = frame_with_modifiers(
            app,
            vec![egui::Event::PointerMoved(at), button(true)],
            modifiers,
        );
        let (actions, _) = frame_with_modifiers(app, vec![button(false)], modifiers);
        app.apply_ui_actions(actions);
    }

    /// The filmstrip bar's stars read the selection's lowest and highest
    /// rating, so photos rated alike show one rating.
    #[test]
    fn the_rating_span_covers_the_whole_selection() {
        let (mut app, dir, paths) = folder_app("nav-rating-span", 4);
        app.set_rating_of(paths[1].clone(), 3);
        app.set_rating_of(paths[2].clone(), 1);
        app.select_single(0);
        app.select_range(2);
        assert_eq!(app.selection_rating_span(), (0, 3));
        app.select_single(1);
        app.select_range(2);
        assert_eq!(app.selection_rating_span(), (1, 3));
        app.select_single(1);
        assert_eq!(app.selection_rating_span(), (3, 3));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The selection bar reads the ratings, flags and scores in one walk of
    /// the selection, and it agrees with each reader on its own.
    #[test]
    fn one_summary_of_the_selection_has_its_stars_and_flags() {
        use crate::app::FlagCoverage;
        use crate::sidecar::Flag;
        let (mut app, dir, paths) = folder_app("nav-summary", 4);
        app.set_rating_of(paths[1].clone(), 3);
        app.set_rating_of(paths[2].clone(), 1);
        app.folder_store.set_flag(&paths[1], Some(Flag::Pick));
        app.folder_store.set_flag(&paths[2], Some(Flag::Pick));
        app.select_single(0);
        app.select_range(2);

        let summary = app.selection_summary(true);
        assert_eq!(summary.rating_span, (0, 3));
        assert_eq!(summary.flag_coverage(None), FlagCoverage::Some);
        assert_eq!(summary.flag_coverage(Some(Flag::Pick)), FlagCoverage::Some);
        assert_eq!(
            summary.flag_coverage(Some(Flag::Reject)),
            FlagCoverage::None
        );
        assert_eq!(summary.score_span, None);

        app.select_single(1);
        app.select_range(2);
        let summary = app.selection_summary(false);
        assert_eq!(summary.rating_span, (1, 3));
        assert_eq!(summary.flag_coverage(Some(Flag::Pick)), FlagCoverage::All);
        assert_eq!(summary.flag_coverage(None), FlagCoverage::None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Filmstrip cells share one height and take their width from the photo,
    /// so a landscape cell is wider than a portrait one.
    #[test]
    fn filmstrip_cells_are_one_height_and_as_wide_as_the_photo() {
        use crate::app::test_support::settled;
        let (mut app, dir, paths) = folder_app("nav-strip-aspect", 3);
        app.thumb_aspect.insert(paths[0].clone(), 3.0 / 2.0);
        app.thumb_aspect.insert(paths[1].clone(), 2.0 / 3.0);
        app.strip_layout = None;
        app.select_single(0);
        app.enter_loupe();
        let _ = settled(&mut app);

        let landscape = app.cell_rect(0).expect("the landscape cell is drawn");
        let portrait = app.cell_rect(1).expect("the portrait cell is drawn");
        assert_eq!(landscape.height(), portrait.height());
        assert!(
            landscape.width() > 2.0 * portrait.width(),
            "landscape {landscape:?} vs portrait {portrait:?}"
        );
        assert!(
            portrait.left() > landscape.right(),
            "the cells don't overlap"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A thumbnail that arrives with a new shape resizes its cell, and one
    /// that resizes a cell left of the screen doesn't move the cells on it.
    #[test]
    fn a_thumbnail_arriving_resizes_its_filmstrip_cell_without_moving_the_rest() {
        use crate::app::test_support::{folder_of, frame, settled};
        // Zero-padded, so position `i` in name order is `paths[i]`.
        let names: Vec<String> = (0..60).map(|i| format!("{i:02}.jpg")).collect();
        let (dir, paths) = folder_of("nav-strip-arrive", &names);
        let mut app = App::new(None);
        app.playlist = Some(Playlist::from_dir(&dir));
        app.recompute_visible();
        app.select_single(30);
        app.enter_loupe();
        for _ in 0..30 {
            let _ = frame(&mut app, Vec::new());
        }
        let (first, _) = app.strip_range();
        assert!(first > 1, "the strip has scrolled to the selection");
        let sel_before = app.cell_rect(30).unwrap();
        let next_before = app.cell_rect(31).unwrap();

        app.remember_thumb_shape(&paths[first - 1], 600, 900);
        app.remember_thumb_shape(&paths[31], 600, 900);
        let _ = settled(&mut app);

        let next = app.cell_rect(31).unwrap();
        assert!(
            next.width() < next_before.width() * 0.5,
            "{next:?} took its portrait shape, was {next_before:?}"
        );
        let sel = app.cell_rect(30).unwrap();
        // egui snaps the scrolled content to whole pixels.
        assert!(
            (sel.left() - sel_before.left()).abs() < 1.0,
            "the selected cell stayed put: {sel:?}, was {sel_before:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One photo's thumbnails at two sizes round to slightly different
    /// shapes, which must not rebuild the filmstrip.
    #[test]
    fn a_thumbnail_rounding_to_a_nearby_shape_keeps_the_strip_layout() {
        let (mut app, dir, paths) = folder_app("nav-strip-rounding", 1);
        app.remember_thumb_shape(&paths[0], 256, 171);
        app.strip_aspects_changed = false;
        app.remember_thumb_shape(&paths[0], 1024, 683);
        assert!(!app.strip_aspects_changed);
        app.remember_thumb_shape(&paths[0], 683, 1024);
        assert!(app.strip_aspects_changed, "a rotation is a new shape");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cmd-click and Shift-click in the filmstrip build a multi-selection, the
    /// Loupe shows the photo clicked last, and the strip outlines every
    /// selected cell.
    #[test]
    fn the_filmstrip_extends_the_selection_with_cmd_and_shift() {
        use crate::app::test_support::settled;
        let (mut app, dir, paths) = folder_app("nav-strip-multi", 8);
        app.select_single(0);
        app.enter_loupe();

        click_strip_cell(&mut app, 1, egui::Modifiers::COMMAND);
        assert_eq!(app.selected_cells(), vec![0, 1]);
        assert_eq!(app.selected_path().as_ref(), Some(&paths[1]));

        click_strip_cell(&mut app, 3, egui::Modifiers::SHIFT);
        assert_eq!(
            app.selected_cells(),
            vec![1, 2, 3],
            "the range runs from the last Cmd-click"
        );
        assert_eq!(app.selected_path().as_ref(), Some(&paths[3]));
        assert_eq!(
            app.selected_paths(),
            paths[1..4].to_vec(),
            "bulk actions act on the range"
        );

        let selection = crate::ui::theme::colors(&app.egui_ctx).selection;
        let outlined = settled(&mut app).outlined(selection);
        for pos in [1, 2, 3] {
            let cell = app.cell_rect(pos).unwrap();
            assert!(
                outlined.contains(&cell),
                "cell {pos} is outlined as selected"
            );
        }
        assert!(!outlined.contains(&app.cell_rect(0).unwrap()));

        click_strip_cell(&mut app, 4, egui::Modifiers::NONE);
        assert_eq!(
            app.selected_cells(),
            vec![4],
            "a plain click collapses the selection"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Loupe always shows a photo, so Cmd-click cannot deselect the last one.
    #[test]
    fn cmd_click_keeps_the_loupe_last_selected_photo() {
        let (mut app, dir, paths) = folder_app("nav-strip-last", 4);
        app.select_single(1);
        app.enter_loupe();
        click_strip_cell(&mut app, 1, egui::Modifiers::COMMAND);
        assert_eq!(app.selected_cells(), vec![1]);
        assert_eq!(app.selected_path().as_ref(), Some(&paths[1]));

        click_strip_cell(&mut app, 3, egui::Modifiers::COMMAND);
        click_strip_cell(&mut app, 3, egui::Modifiers::COMMAND);
        assert_eq!(app.selected_cells(), vec![1]);
        assert_eq!(
            app.selected_path().as_ref(),
            Some(&paths[1]),
            "the Loupe falls back to the one left"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_arrows_in_the_filmstrip_extend_the_selection() {
        let (mut app, dir, paths) = folder_app("nav-strip-shift", 6);
        app.select_single(3);
        app.enter_loupe();
        app.focus = Region::Filmstrip;
        app.nav_arrow(1, 0, true);
        app.nav_arrow(1, 0, true);
        assert_eq!(app.selected_cells(), vec![3, 4, 5]);
        assert_eq!(app.selected_path().as_ref(), Some(&paths[5]));
        app.nav_arrow(-1, 0, true);
        app.nav_arrow(-1, 0, true);
        app.nav_arrow(-1, 0, true);
        assert_eq!(
            app.selected_cells(),
            vec![2, 3],
            "the range flips past the anchor"
        );
        app.nav_arrow(1, 0, false);
        assert_eq!(app.selected_cells(), vec![3], "a plain arrow collapses it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
