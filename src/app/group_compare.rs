// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Loupe's group pane: whether a grouped photo shows it, how sharp its
//! tiles are, and the members picked to become the representative or to
//! be trashed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use web_time::Instant;

use super::{App, PendingConfirm, ViewMode};
#[cfg(not(target_arch = "wasm32"))]
use crate::decode::image_decode::{DecodedImage, DecodedImageFields};
#[cfg(not(target_arch = "wasm32"))]
use crate::jobs::loader::Loader;
use crate::navigation::FlagFilter;
use crate::renderer::Renderer;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GroupView {
    /// The Loupe as for a photo in no group.
    #[default]
    Edit,
    /// The group pane beside the photo.
    Compare,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TileFidelity {
    /// Each tile samples the member's preview.
    #[default]
    Speed,
    /// Each tile is cut from the member's full-resolution decode. Native
    /// only: the web build keeps one full decode in a 4 GB heap.
    Full,
}

/// How a tile click changes the picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickHow {
    /// A plain click: pick only this member, or clear the picks when it is
    /// already the only one.
    Only,
    /// Cmd-click: add or remove this member.
    Toggle,
    /// Shift-click: pick every member from the anchor to this one in the
    /// pane's order, across pages.
    Range,
}

/// The members tile clicks picked, in the pane's order, and the member a
/// range extends from. Either can name a photo that has since left the
/// group, so `App::group_picks` filters on read.
#[derive(Debug, Default)]
pub(super) struct GroupPicks {
    picked: Vec<PathBuf>,
    anchor: Option<PathBuf>,
}

/// The zoom square every tile samples: its center in uv and its side as a
/// fraction of the photo's short side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Square {
    pub(crate) center: egui::Pos2,
    pub(crate) side: f32,
}

/// The square in uv of a `w`×`h` image, `side` of the short side across,
/// centered on `center` and kept inside the image.
pub(crate) fn compare_zoom_uv(w: u32, h: u32, center: egui::Pos2, side: f32) -> egui::Rect {
    let short = w.min(h) as f32;
    let half = egui::vec2(side * short / w as f32, side * short / h as f32) / 2.0;
    let c = egui::pos2(
        center.x.clamp(half.x, 1.0 - half.x),
        center.y.clamp(half.y, 1.0 - half.y),
    );
    egui::Rect::from_min_max(c - half, c + half)
}

/// The whole pixels `uv` covers in a `w`×`h` image, as (x, y, width,
/// height): at least one pixel each way and never past the edge. `None` for
/// an image with no pixels.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "the web build has no Full tile fidelity")
)]
pub(crate) fn crop_px(w: u32, h: u32, uv: egui::Rect) -> Option<(u32, u32, u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let px = |v: f32, n: u32| ((v.clamp(0.0, 1.0) * n as f32).round() as u32).min(n);
    let (x0, y0) = (px(uv.min.x, w).min(w - 1), px(uv.min.y, h).min(h - 1));
    let (x1, y1) = (px(uv.max.x, w).max(x0 + 1), px(uv.max.y, h).max(y0 + 1));
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// What a tile has of its member's full-resolution crop. Only `None` on
/// the web, which has no Full.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "the web build has no Full tile fidelity")
)]
enum Full {
    None,
    /// The full decode is requested and not yet cut.
    Waiting,
    Ready {
        id: egui::TextureId,
        square: Square,
    },
    /// The decode came back with nothing for this square, so the tile stays
    /// on its preview rather than asking again every frame.
    Failed(Square),
}

/// One member on the pane's page: its preview texture and, in Full, the
/// crop of its full decode.
pub(crate) struct Tile {
    pub(crate) path: PathBuf,
    speed: egui::TextureId,
    w: u32,
    h: u32,
    full: Full,
}

impl Tile {
    pub(crate) fn new(path: PathBuf, speed: egui::TextureId, w: u32, h: u32) -> Self {
        Self {
            path,
            speed,
            w,
            h,
            full: Full::None,
        }
    }

    /// The texture to draw for `square` and the uv to sample it at: the crop
    /// when it was cut for this square, else the preview.
    pub(crate) fn texture(&self, square: Square) -> (egui::TextureId, egui::Rect) {
        match self.full {
            Full::Ready { id, square: s } if s == square => (
                id,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            ),
            _ => (
                self.speed,
                compare_zoom_uv(self.w, self.h, square.center, square.side),
            ),
        }
    }

    /// True while Full has no crop for `square` and may still get one.
    pub(crate) fn full_loading(&self, square: Square) -> bool {
        match self.full {
            Full::Ready { square: s, .. } | Full::Failed(s) => s != square,
            Full::None | Full::Waiting => true,
        }
    }

    pub(crate) fn textures(&self) -> impl Iterator<Item = egui::TextureId> {
        let crop = match self.full {
            Full::Ready { id, .. } => Some(id),
            _ => None,
        };
        std::iter::once(self.speed).chain(crop)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drop_full(&mut self, r: &mut Renderer) {
        if let Full::Ready { id, .. } = self.full {
            r.free_thumb(id);
        }
        self.full = Full::None;
    }
}

/// How long the square has to stay put before Full cuts new crops, so a
/// drag doesn't queue a decode per frame.
#[cfg(not(target_arch = "wasm32"))]
const RECROP_AFTER: Duration = Duration::from_millis(300);

/// The loader keeps three full decodes and the Loupe's own zoom shares them,
/// so two in flight are never evicted before they are cut.
#[cfg(not(target_arch = "wasm32"))]
const FULL_IN_FLIGHT: usize = 2;

/// The pixels of `img` inside `(x, y, w, h)`, or `None` when the buffer
/// does not hold them.
#[cfg(not(target_arch = "wasm32"))]
fn crop_image(img: &DecodedImage, (x, y, w, h): (u32, u32, u32, u32)) -> Option<DecodedImage> {
    let bpp = img.pixel_format.bytes_per_pixel();
    let stride = img.width as usize * bpp;
    let row = w as usize * bpp;
    let mut rgba = Vec::with_capacity(row * h as usize);
    for r in y as usize..y as usize + h as usize {
        let start = r * stride + x as usize * bpp;
        rgba.extend_from_slice(img.rgba.get(start..start + row)?);
    }
    Some(DecodedImage::new_tracked(DecodedImageFields {
        width: w,
        height: h,
        rgba,
        pixel_format: img.pixel_format,
    }))
}

/// Bring each Full tile on the page toward a crop of the current square:
/// cut any full decode that has landed, and once the square has settled,
/// request decodes for stale tiles, `FULL_IN_FLIGHT` at a time. Sets
/// `wake_at` while a re-crop waits on the square settling.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sync_full_crops(
    tiles: &mut CompareTiles,
    square: Square,
    loader: &mut Loader,
    r: &mut Renderer,
) {
    let now = Instant::now();
    if tiles.square != square {
        tiles.square = square;
        tiles.square_moved = now;
    }
    let settled = now.duration_since(tiles.square_moved) >= RECROP_AFTER;
    let mut in_flight = tiles
        .members
        .iter()
        .flatten()
        .filter(|t| matches!(t.full, Full::Waiting))
        .count();
    tiles.wake_at = None;
    for tile in tiles.members.iter_mut().flatten() {
        if tile.full_loading(square) && !matches!(tile.full, Full::Waiting) {
            if !settled {
                tiles.wake_at = Some(tiles.square_moved + RECROP_AFTER);
                continue;
            }
            if in_flight == FULL_IN_FLIGHT {
                continue;
            }
            tile.drop_full(r);
            loader.request_full(tile.path.clone());
            tile.full = Full::Waiting;
            in_flight += 1;
        }
        if !matches!(tile.full, Full::Waiting) {
            continue;
        }
        if let Some(img) = loader.get_full(&tile.path) {
            let uv = compare_zoom_uv(img.width, img.height, square.center, square.side);
            let crop = crop_px(img.width, img.height, uv).and_then(|px| crop_image(&img, px));
            tile.full = match crop.and_then(|crop| r.upload_egui_image(&crop, true)) {
                Some(id) => Full::Ready { id, square },
                None => Full::Failed(square),
            };
            in_flight -= 1;
        } else if !loader.full_inflight(&tile.path) {
            tile.full = Full::Failed(square);
            in_flight -= 1;
        }
    }
}

/// Free every crop, for leaving Full.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn drop_full_crops(tiles: &mut CompareTiles, r: &mut Renderer) {
    for tile in tiles.members.iter_mut().flatten() {
        tile.drop_full(r);
    }
    tiles.wake_at = None;
}

pub(crate) struct GroupCompare {
    /// The photo whose faces the zoom square was last framed on, so it is
    /// framed once and then left where the person moves it.
    framed: Option<PathBuf>,
    /// One mipped texture per group member, keyed on the members and
    /// the preview size, so a resize or another group re-uploads the set.
    tiles: Option<CompareTiles>,
    /// Center of the zoomed square in uv, shared by every member.
    center: egui::Pos2,
    /// The pointer was over the zoom marker last frame.
    marker_hovered: bool,
    /// The pointer is over the shown photo in Compare, square or not.
    photo_hovered: bool,
    /// The zoomed square's side as a fraction of the photo's short
    /// side. `LIGHTPHOTOS_COMPARE_SIDE` sets the start, 0.15 by default.
    side: f32,
    /// Whether a grouped photo's Loupe shows the group pane. Kept across
    /// photos for the session, not saved.
    view: GroupView,
    fidelity: TileFidelity,
    /// The members tile clicks picked in the Compare pane, waiting for Set
    /// as representative or Delete.
    picks: GroupPicks,
    /// The Compare pane's own flag filter over the shown group's tiles.
    flag_filter: FlagFilter,
    /// The photos Compare opened on from a selection rather than a group.
    /// It stands in for the group while the shown photo is one of them, and
    /// goes when Compare closes or the Loupe leaves them.
    adhoc: Option<AdhocSet>,
}

/// See [`GroupCompare::adhoc`].
#[derive(Debug)]
struct AdhocSet {
    /// In the Grid's order.
    paths: Vec<PathBuf>,
    /// The selection Compare opened from, put back when Compare closes on
    /// one of `paths`, so C opens it again. Stored as photo paths, not cell
    /// indices: rejecting or rating a member while Compare is open re-filters
    /// the Grid, and a stored index would then name a different photo or run
    /// past the end. The paths are re-placed to cells at restore.
    selected: Vec<PathBuf>,
}

impl GroupCompare {
    pub(super) fn new() -> Self {
        Self {
            tiles: None,
            center: egui::pos2(0.5, 0.5),
            marker_hovered: false,
            photo_hovered: false,
            side: std::env::var("LIGHTPHOTOS_COMPARE_SIDE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.15),
            view: GroupView::default(),
            fidelity: TileFidelity::default(),
            picks: GroupPicks::default(),
            flag_filter: FlagFilter::NotRejected,
            adhoc: None,
            framed: None,
        }
    }
}

impl App {
    /// Upload a mipped texture for each member of the shown photo's
    /// group, the shown photo among them, requesting previews as needed. A
    /// photo in no group, or the Edit view, leaves `compare_tiles` empty, which keeps
    /// the Loupe whole.
    /// The Compare tiles waiting on their full decode, read from the live
    /// tiles, so closing Compare by any path stops holding them. Held until
    /// each tile crops its full, so one that lands beside another in a
    /// drain is never evicted before the tile reads it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn compare_fulls_waiting(&self) -> Vec<PathBuf> {
        self.group_compare
            .tiles
            .iter()
            .flat_map(|tiles| tiles.members.iter().flatten())
            .filter(|t| matches!(t.full, Full::Waiting))
            .map(|t| t.path.clone())
            .collect()
    }

    /// The Compare tiles whose preview has not been uploaded yet, at the
    /// size they ask for. Held like `compare_fulls_waiting`, so previews
    /// landing in one drain do not evict one another before
    /// `sync_compare_tiles` uploads them, and are not asked for again.
    pub(super) fn compare_previews_waiting(&self) -> Vec<(PathBuf, u32)> {
        let Some(tiles) = &self.group_compare.tiles else {
            return Vec::new();
        };
        let px = tiles.key.1;
        tiles
            .members
            .iter()
            .zip(tiles.page_paths())
            .filter(|(slot, _)| slot.is_none())
            .map(|(_, path)| (path.clone(), px))
            .collect()
    }

    /// For leaving the Loupe or forgetting its decodes, which drops the full
    /// decodes the Compare tiles wait on: they ask again, rather than
    /// staying soft as failures.
    pub(super) fn forget_compare_fulls_waiting(&mut self) {
        let Some(tiles) = &mut self.group_compare.tiles else {
            return;
        };
        for tile in tiles.members.iter_mut().flatten() {
            if matches!(tile.full, Full::Waiting) {
                tile.full = Full::None;
            }
        }
    }

    pub(super) fn sync_compare_tiles(&mut self) {
        // Compare only paints in the Loupe. Leaving it for the Grid, or
        // closing the pane with Edit, frees the tile textures: otherwise the
        // mode-guard early return left up to a page of previews (and any Full
        // crops) held for the whole Grid session.
        if self.mode != ViewMode::Loupe || self.group_compare.view == GroupView::Edit {
            if let (Some(tiles), Some(r)) =
                (self.group_compare.tiles.take(), self.renderer.as_mut())
            {
                tiles.free(r);
            }
            return;
        }
        // `LIGHTPHOTOS_COMPARE_PX` caps the tile textures below the Loupe's size.
        let px = std::env::var("LIGHTPHOTOS_COMPARE_PX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| self.preview_px());
        let square = self.compare_square();
        let Some(shown) = self.selected_path() else {
            return;
        };
        let paths: Vec<PathBuf> = self.compare_set().map(|(m, _)| m).unwrap_or_default();
        let order = self.compare_order(paths.clone());
        let (Some(loader), Some(r)) = (self.loader.as_mut(), self.renderer.as_mut()) else {
            return;
        };
        if let Some(stale) = self
            .group_compare
            .tiles
            .take_if(|t| t.key != (paths.clone(), px))
        {
            stale.free(r);
            self.group_compare.picks = GroupPicks::default();
        }
        if paths.is_empty() {
            return;
        }
        let tiles = self.group_compare.tiles.get_or_insert_with(|| {
            let page = order.iter().position(|p| *p == shown).unwrap_or(0) / COMPARE_PAGE;
            CompareTiles {
                key: (paths.clone(), px),
                order: order.clone(),
                shown: shown.clone(),
                page,
                members: Vec::new(),
                loaded_page: usize::MAX,
                sizes: HashMap::new(),
                square,
                square_moved: Instant::now(),
                wake_at: None,
                opened: Instant::now(),
                bytes: 0,
                upload_ms: 0.0,
                reported: false,
            }
        });
        tiles.shown = shown;
        if tiles.order != order {
            // A score landed or the flag filter changed: move the page's
            // tiles to their new slots rather than upload them again. A
            // shorter order can leave the page past its end.
            tiles.order = order;
            tiles.page = tiles.page.min(tiles.pages().saturating_sub(1));
            if tiles.loaded_page == tiles.page {
                let mut old: Vec<Tile> = tiles.members.drain(..).flatten().collect();
                let slots = tiles
                    .page_paths()
                    .iter()
                    .map(|p| {
                        let at = old.iter().position(|t| t.path == *p)?;
                        Some(old.swap_remove(at))
                    })
                    .collect();
                tiles.members = slots;
                for t in old {
                    t.textures().for_each(|id| r.free_thumb(id));
                }
            }
        }
        if tiles.loaded_page != tiles.page {
            for t in tiles.members.drain(..).flatten() {
                t.textures().for_each(|id| r.free_thumb(id));
            }
            tiles.members = (0..tiles.page_paths().len()).map(|_| None).collect();
            tiles.loaded_page = tiles.page;
        }
        let page_paths = tiles.page_paths().to_vec();
        for (slot, path) in tiles.members.iter_mut().zip(&page_paths) {
            if slot.is_some() {
                continue;
            }
            let Some(img) = loader.get_preview(path, px) else {
                // On wasm32 `request_web_preview` requests these.
                #[cfg(not(target_arch = "wasm32"))]
                loader.request_preview(path.clone(), px);
                continue;
            };
            let t = Instant::now();
            if let Some(id) = r.upload_egui_image(&img, true) {
                tiles.upload_ms += t.elapsed().as_secs_f32() * 1000.0;
                // Level 0 plus a full mip chain is 4/3 of it.
                tiles.bytes += img.width as u64 * img.height as u64 * 4 * 4 / 3;
                tiles.sizes.insert(path.clone(), (img.width, img.height));
                *slot = Some(Tile::new(path.clone(), id, img.width, img.height));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        match self.group_compare.fidelity {
            TileFidelity::Full => sync_full_crops(tiles, square, loader, r),
            TileFidelity::Speed => drop_full_crops(tiles, r),
        }
        if !tiles.reported && tiles.members.iter().all(Option::is_some) {
            tiles.reported = true;
            eprintln!(
                "compare: {} tiles at preview {px}px drawn {:.0} ms after open, upload cpu {:.1} ms, gpu {:.0} MB",
                tiles.members.len(),
                tiles.opened.elapsed().as_secs_f32() * 1000.0,
                tiles.upload_ms,
                tiles.bytes as f64 / 1e6
            );
        }
    }

    /// Center the zoom square on the face nearest the top-left of the pane's
    /// first photo, the representative, and size it to hold that face, once
    /// per photo. A
    /// photo with no faces leaves the square where it was.
    pub(super) fn frame_compare_on_faces(&mut self) {
        if self.mode != ViewMode::Loupe || self.group_compare.view != GroupView::Compare {
            return;
        }
        let Some(first) = self
            .compare_rep()
            .or_else(|| self.group_compare.tiles.as_ref()?.order.first().cloned())
        else {
            return;
        };
        if self.group_compare.framed.as_ref() == Some(&first) {
            return;
        }
        let Some(frame) = self.face_frame(&first) else {
            return;
        };
        if let Some(f) = frame {
            self.group_compare.center = egui::pos2(f.center.0, f.center.1);
            self.group_compare.side = f.side;
            self.request_redraw();
        }
        self.group_compare.framed = Some(first);
    }

    /// When a Full re-crop is waiting on the zoom square to settle, the
    /// moment it may start. No decode is in flight to wake the frame loop
    /// then, so `pump` polls until it passes and redraws.
    pub(crate) fn compare_wake_at(&self) -> Option<Instant> {
        self.group_compare.tiles.as_ref()?.wake_at
    }

    /// The pane's tiles. `None` outside Compare and for a photo in no group.
    pub(crate) fn compare_tiles(&self) -> Option<&CompareTiles> {
        self.group_compare.tiles.as_ref()
    }

    /// The zoomed square in uv on a `w` x `h` photo.
    pub(crate) fn compare_square_uv(&self, w: u32, h: u32) -> egui::Rect {
        compare_zoom_uv(w, h, self.group_compare.center, self.group_compare.side)
    }

    /// The zoomed square's side as a fraction of the photo's short side.
    pub(crate) fn compare_side(&self) -> f32 {
        self.group_compare.side
    }

    /// Moves the zoomed square during a drag, without a redraw request, since
    /// the drag repaints.
    pub(crate) fn place_compare_center(&mut self, center: egui::Pos2) {
        self.group_compare.center = center;
    }

    pub(super) fn set_compare_center(&mut self, center: egui::Pos2) {
        self.group_compare.center = center;
        self.request_redraw();
    }

    pub(super) fn set_compare_page(&mut self, page: usize) {
        if let Some(t) = self.group_compare.tiles.as_mut() {
            t.page = page.min(t.pages().saturating_sub(1));
        }
    }

    /// Whether the pointer is over the zoom marker, and over the shown photo,
    /// as this frame drew them.
    pub(crate) fn set_compare_hover(&mut self, marker: bool, photo: bool) {
        self.group_compare.marker_hovered = marker;
        self.group_compare.photo_hovered = photo;
    }

    pub(crate) fn compare_photo_hovered(&self) -> bool {
        self.group_compare.photo_hovered
    }

    /// Shift+wheel over the zoom marker resizes it. False when the pointer
    /// is elsewhere.
    pub(super) fn resize_compare_square(&mut self, factor: f32) -> bool {
        if !self.group_compare.marker_hovered {
            return false;
        }
        self.group_compare.side = (self.group_compare.side / factor).clamp(0.02, 1.0);
        true
    }

    pub(crate) fn group_view(&self) -> GroupView {
        self.group_compare.view
    }

    pub(crate) fn tile_fidelity(&self) -> TileFidelity {
        self.group_compare.fidelity
    }

    pub(crate) fn compare_square(&self) -> Square {
        Square {
            center: self.group_compare.center,
            side: self.group_compare.side,
        }
    }

    /// The shown photo's group's members' names and its representative's,
    /// when one was chosen.
    fn shown_group(&self) -> Option<(&[std::ffi::OsString], Option<&std::ffi::OsString>)> {
        let shown = self.selected_path()?;
        let groups = self.folder_store.groups()?;
        let g = groups.get(groups.group_of(shown.file_name()?)?)?;
        Some((g.members(), g.rep()))
    }

    /// The selection Compare opened on, while the shown photo is one of it.
    fn shown_adhoc(&self) -> Option<&AdhocSet> {
        let shown = self.selected_path()?;
        self.group_compare
            .adhoc
            .as_ref()
            .filter(|s| s.paths.contains(&shown))
    }

    /// What Compare shows for the shown photo: the selection it opened on
    /// while the photo is one of those, else the photo's group, as paths
    /// with the representative's. A selection has no representative. Both
    /// lose a photo once it leaves the folder: a stack in Apple Photos keeps
    /// a deleted one on record, in case it is restored there.
    fn compare_set(&self) -> Option<(Vec<PathBuf>, Option<PathBuf>)> {
        let pl = self.playlist.as_ref()?;
        let present = |p: &PathBuf| pl.index_of_photo(p).is_some();
        if let Some(set) = self.shown_adhoc() {
            let paths = set.paths.iter().filter(|p| present(p));
            return Some((paths.cloned().collect(), None));
        }
        let (members, rep) = self.shown_group()?;
        let dir = pl.dir()?;
        Some((
            members
                .iter()
                .map(|m| dir.join(m))
                .filter(present)
                .collect(),
            rep.map(|r| dir.join(r)),
        ))
    }

    /// Whether the shown photo has a set to compare: a group, or the
    /// selection Compare opened on.
    pub(crate) fn has_compare_set(&self) -> bool {
        self.shown_adhoc().is_some() || self.shown_group().is_some()
    }

    /// True while Compare shows a selection rather than a group, which has
    /// no representative to set.
    pub(crate) fn comparing_selection(&self) -> bool {
        self.group_compare.view == GroupView::Compare && self.shown_adhoc().is_some()
    }

    /// Drop the selection Compare opened on once the Loupe shows a photo
    /// outside it.
    pub(super) fn forget_adhoc_off_set(&mut self) {
        if self.group_compare.adhoc.is_some() && self.shown_adhoc().is_none() {
            self.group_compare.adhoc = None;
        }
    }

    /// The Grid position of `path`, when it is visible.
    fn position_of(&self, path: &Path) -> Option<usize> {
        let pl = self.playlist.as_ref()?;
        self.visible.iter().position(|&i| pl.entry(i) == Some(path))
    }

    /// The photo behind each of `cells`, in order, dropping any cell with no
    /// photo. No group expansion: these are the selected cells themselves.
    fn cells_as_paths(&self, cells: impl Iterator<Item = usize>) -> Vec<PathBuf> {
        let Some(pl) = self.playlist.as_ref() else {
            return Vec::new();
        };
        cells
            .filter_map(|c| self.visible.get(c).copied())
            .filter_map(|i| pl.entry(i).map(Path::to_path_buf))
            .collect()
    }

    /// Open Compare on `paths`, 2 to [`COMPARE_SELECTION_MAX`] photos that
    /// need not share a group, showing the first of them that is shown or
    /// selected.
    pub(super) fn compare_selection(&mut self, paths: Vec<PathBuf>) {
        let shown = self
            .selected_path()
            .filter(|p| paths.contains(p))
            .or_else(|| paths.first().cloned());
        let Some(pos) = shown.and_then(|p| self.position_of(&p)) else {
            return;
        };
        // The shown photo alone is selected, so a rating or flag with no
        // tile picked lands on it, as in a group. Closing Compare puts the
        // selection back, kept as paths so a re-filter while Compare is open
        // can't shift it onto the wrong photos.
        let selected = self.cells_as_paths(self.selected.iter().copied());
        self.selected = std::collections::BTreeSet::from([pos]);
        let set = AdhocSet { paths, selected };
        self.sel = Some(pos);
        self.anchor = Some(pos);
        self.group_compare.adhoc = Some(set);
        if self.mode == ViewMode::Loupe {
            self.load_selected();
        } else {
            self.enter_loupe();
        }
        if self.rail_lit() != Some(super::RailItem::GroupCompare) {
            self.click_rail(super::RailItem::GroupCompare);
        }
        self.request_redraw();
    }

    /// `paths` in the pane's order: highest score first, unscored last, and
    /// ties in the order given.
    pub(super) fn by_score(&self, mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
        paths.sort_by_key(|p| {
            std::cmp::Reverse(self.folder_store.score(p).map(|(s, _)| s.score.value))
        });
        paths
    }

    /// The shown group's representative, when one was chosen. A selection
    /// has none.
    pub(crate) fn compare_rep(&self) -> Option<PathBuf> {
        if self.shown_adhoc().is_some() {
            return None;
        }
        let rep = self.shown_group()?.1?;
        Some(self.open_dir()?.join(rep))
    }

    /// The members the pane shows, in its order: the representative, then
    /// the rest `by_score`, less those its flag filter hides.
    pub(super) fn compare_order(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut order = self.by_score(paths);
        if let Some(at) = self
            .compare_rep()
            .and_then(|rep| order.iter().position(|p| *p == rep))
        {
            order[..=at].rotate_right(1);
        }
        let filter = self.group_compare.flag_filter;
        order.retain(|p| filter.matches(self.flag_of(p)));
        order
    }

    pub(crate) fn compare_flag_filter(&self) -> crate::navigation::FlagFilter {
        self.group_compare.flag_filter
    }

    pub(super) fn set_compare_flag_filter(&mut self, filter: crate::navigation::FlagFilter) {
        self.group_compare.flag_filter = filter;
        self.request_redraw();
    }

    /// The shown group's members in the pane's order (`compare_order`) and
    /// its representative's path, if any. `None` while the pane is closed.
    fn pane_members(&self) -> Option<(Vec<PathBuf>, Option<PathBuf>)> {
        if self.mode != ViewMode::Loupe || self.group_compare.view != GroupView::Compare {
            return None;
        }
        let (members, rep) = self.compare_set()?;
        Some((self.compare_order(members), rep))
    }

    /// The members a pick may name: the shown group's, in the pane's order,
    /// other than the representative. `None` while the pane is closed.
    fn pickable(&self) -> Option<Vec<PathBuf>> {
        let (members, rep) = self.pane_members()?;
        Some(
            members
                .into_iter()
                .filter(|m| Some(m) != rep.as_ref())
                .collect(),
        )
    }

    /// A member's stars, for its tile.
    pub(crate) fn member_rating(&self, path: &Path) -> u8 {
        self.rating_of(path)
    }

    /// A member's stored score and whether it went stale, for its tile.
    pub(crate) fn member_score(
        &self,
        path: &Path,
    ) -> Option<(&crate::scoring::quality::QualityScore, bool)> {
        self.folder_store
            .score(path)
            .map(|(s, stale)| (&s.score, stale))
    }

    /// Rate a member of the shown group from its tile, the representative
    /// included, without touching the picks. Nothing for any other photo.
    pub(super) fn rate_group_member(&mut self, path: PathBuf, stars: u8) {
        if self
            .pane_members()
            .is_some_and(|(members, _)| members.contains(&path))
        {
            self.set_rating_of(path, stars);
        }
    }

    /// A member's flag, for its tile.
    pub(crate) fn member_flag(&self, path: &Path) -> Option<crate::sidecar::Flag> {
        self.flag_of(path)
    }

    /// Flag a member of the shown group from its tile, as
    /// `rate_group_member` rates one.
    pub(super) fn flag_group_member(&mut self, path: PathBuf, flag: Option<crate::sidecar::Flag>) {
        if self
            .pane_members()
            .is_some_and(|(members, _)| members.contains(&path))
        {
            self.set_flag_of(path, flag);
        }
    }

    /// The picked members that are still members of the shown photo's group
    /// other than its representative, in the pane's order. Empty while the
    /// pane is closed. Showing another photo clears them (`load_selected`).
    pub(crate) fn group_picks(&self) -> Vec<&Path> {
        let Some(pickable) = self.pickable() else {
            return Vec::new();
        };
        self.group_compare
            .picks
            .picked
            .iter()
            .filter(|p| pickable.contains(p))
            .map(PathBuf::as_path)
            .collect()
    }

    pub(super) fn set_group_view(&mut self, view: GroupView) {
        self.group_compare.view = view;
        if view == GroupView::Edit {
            self.clear_group_picks();
            let shown = self.selected_path();
            if let Some(set) = self.group_compare.adhoc.take() {
                if shown.is_some_and(|p| set.paths.contains(&p)) {
                    // Re-place the kept paths to the Grid's current cells,
                    // dropping any photo the Grid no longer shows.
                    self.selected = set
                        .selected
                        .iter()
                        .filter_map(|p| self.position_of(p))
                        .collect();
                    self.selected.extend(self.sel);
                }
            }
        }
        self.request_redraw();
    }

    pub(super) fn set_tile_fidelity(&mut self, fidelity: TileFidelity) {
        self.group_compare.fidelity = fidelity;
        self.request_redraw();
    }

    /// Change the picks for a click on `path`'s tile. A plain click on the
    /// representative clears them; a Cmd- or Shift-click on it does nothing.
    pub(super) fn pick_group_tile(&mut self, path: PathBuf, how: PickHow) {
        let Some(pickable) = self.pickable() else {
            return;
        };
        let Some(at) = pickable.iter().position(|p| *p == path) else {
            if how == PickHow::Only {
                self.clear_group_picks();
                self.request_redraw();
            }
            return;
        };
        let current: Vec<PathBuf> = self
            .group_picks()
            .into_iter()
            .map(Path::to_path_buf)
            .collect();
        let anchor = self
            .group_compare
            .picks
            .anchor
            .as_ref()
            .and_then(|a| pickable.iter().position(|p| p == a));
        let (picked, anchor) = match (how, anchor) {
            (PickHow::Only, _) if current == [path.clone()] => (Vec::new(), None),
            (PickHow::Only, _) | (PickHow::Range, None) => (vec![path.clone()], Some(path)),
            (PickHow::Toggle, _) => {
                let mut picked = current;
                match picked.iter().position(|p| *p == path) {
                    Some(i) => {
                        picked.remove(i);
                    }
                    None => picked.push(path.clone()),
                }
                (picked, Some(path))
            }
            (PickHow::Range, Some(a)) => {
                let range = pickable[a.min(at)..=a.max(at)].to_vec();
                (range, self.group_compare.picks.anchor.clone())
            }
        };
        self.group_compare.picks = GroupPicks {
            picked: pickable
                .into_iter()
                .filter(|p| picked.contains(p))
                .collect(),
            anchor,
        };
        self.request_redraw();
    }

    pub(super) fn clear_group_picks(&mut self) {
        self.group_compare.picks = GroupPicks::default();
    }

    /// Make the picked member the representative. Nothing unless exactly
    /// one member is picked.
    /// Make `path`, a member the pane shows other than the representative,
    /// the representative, from its tile's hover button. Clears the picks.
    pub(super) fn set_member_as_rep(&mut self, path: PathBuf) {
        if self.comparing_selection() || !self.pickable().is_some_and(|m| m.contains(&path)) {
            return;
        }
        self.clear_group_picks();
        self.set_group_rep(&path);
        self.request_redraw();
    }

    /// Pick only `path`, a member the pane shows other than the
    /// representative, and ask to delete it, from its tile's Delete.
    pub(super) fn request_delete_member(&mut self, path: PathBuf) {
        if !self.pickable().is_some_and(|m| m.contains(&path)) {
            return;
        }
        self.group_compare.picks = GroupPicks {
            picked: vec![path.clone()],
            anchor: Some(path),
        };
        self.request_delete_picks();
    }

    /// Open the confirm for trashing the picks, when there are any and no
    /// other delete is running. Apple Photos' go at once: macOS asks.
    pub(super) fn request_delete_picks(&mut self) {
        if !self.delete_available() || self.group_picks().is_empty() {
            return;
        }
        if self.deletes_from_photos() {
            self.delete_group_picks();
        } else {
            self.pending_confirm = Some(PendingConfirm::DeletePicks);
            self.request_redraw();
        }
    }

    /// Trash the picks, for the confirm's Delete.
    pub(super) fn delete_group_picks(&mut self) {
        let paths = self
            .group_picks()
            .into_iter()
            .map(Path::to_path_buf)
            .collect();
        // The user can still tell macOS no, and then the picks stay. The ones
        // that go leave the pane, so `group_picks` drops them.
        if !self.deletes_from_photos() {
            self.clear_group_picks();
        }
        self.start_delete(paths);
    }
}

/// `LIGHTPHOTOS_COMPARE_PANE=paint` draws the pane with a bare painter
/// as the first version did; anything else allocates it inside a ScrollArea.
pub(crate) fn compare_claims_pane() -> bool {
    std::env::var("LIGHTPHOTOS_COMPARE_PANE").as_deref() != Ok("paint")
}

pub(crate) struct CompareTiles {
    /// Every member of the group, and the preview size the textures were made at.
    key: (Vec<PathBuf>, u32),
    /// The members as the pane lays them out, highest score first
    /// (`App::by_score`). Pages cut this, not `key`, so a score landing
    /// reorders the tiles without reloading them.
    order: Vec<PathBuf>,
    /// The member the Loupe shows, which the marker and the tile outline follow.
    pub(crate) shown: PathBuf,
    /// Which `COMPARE_PAGE`-sized run of the members the pane shows. It starts
    /// on the shown photo's run, but paging away leaves the representative
    /// with no tile.
    pub(crate) page: usize,
    /// One slot per member of `page_paths`, filled once its texture uploads.
    pub(crate) members: Vec<Option<Tile>>,
    /// The page `members` holds, so a page turn frees the old textures.
    loaded_page: usize,
    /// Pixel size of every member uploaded so far, which keeps the marker on
    /// the shown photo when its tile is on another page.
    pub(crate) sizes: HashMap<PathBuf, (u32, u32)>,
    /// The zoom square as of the last sync, and when it last changed, which
    /// Full waits on before cutting new crops.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "the web build has no Full tile fidelity")
    )]
    square: Square,
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "the web build has no Full tile fidelity")
    )]
    square_moved: Instant,
    wake_at: Option<Instant>,
    opened: Instant,
    bytes: u64,
    upload_ms: f32,
    reported: bool,
}

/// The most photos Compare opens on from a selection.
pub(crate) const COMPARE_SELECTION_MAX: usize = 6;

/// Tiles per page. The web build keeps fewer textures and decodes.
#[cfg(target_arch = "wasm32")]
pub(crate) const COMPARE_PAGE: usize = 4;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const COMPARE_PAGE: usize = 9;

impl CompareTiles {
    fn free(self, r: &mut Renderer) {
        for t in self.members.into_iter().flatten() {
            t.textures().for_each(|id| r.free_thumb(id));
        }
    }

    /// The members the pane lays out, after its flag filter.
    pub(crate) fn group_len(&self) -> usize {
        self.order.len()
    }

    pub(crate) fn pages(&self) -> usize {
        self.group_len().div_ceil(COMPARE_PAGE)
    }

    /// The members on `page`, the last page possibly short.
    pub(crate) fn page_paths(&self) -> &[PathBuf] {
        let start = (self.page * COMPARE_PAGE).min(self.group_len());
        &self.order[start..(start + COMPARE_PAGE).min(self.group_len())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::nav::tests::{cells, group_photos};
    use crate::app::test_support::folder_app;

    /// A Compare pane of `paths` with one tile uploaded and waiting on its
    /// full decode, and the rest still waiting on their previews.
    fn waiting_tiles(app: &App, paths: &[PathBuf], px: u32) -> CompareTiles {
        let mut first = Tile::new(paths[0].clone(), egui::TextureId::Managed(1), 4, 3);
        first.full = Full::Waiting;
        let mut members: Vec<Option<Tile>> = paths.iter().map(|_| None).collect();
        members[0] = Some(first);
        CompareTiles {
            key: (paths.to_vec(), px),
            order: paths.to_vec(),
            shown: paths[0].clone(),
            page: 0,
            members,
            loaded_page: 0,
            sizes: HashMap::new(),
            square: app.compare_square(),
            square_moved: Instant::now(),
            wake_at: None,
            opened: Instant::now(),
            bytes: 0,
            upload_ms: 0.0,
            reported: false,
        }
    }

    /// The Compare tiles' waiting previews are held, so they cannot evict
    /// one another before they upload; and leaving the Loupe, which drops
    /// the fulls the tiles wait on, has them ask again on the way back
    /// instead of staying soft as failures.
    #[test]
    fn compare_tiles_hold_their_previews_and_ask_again_after_a_round_trip() {
        let (mut app, dir, paths) = folder_app("compare-hold", 3);
        app.loader = Some(crate::jobs::loader::Loader::queue_only_for_test());
        app.sel = Some(0);
        app.want = Some(paths[0].clone());
        app.mode = ViewMode::Loupe;
        app.group_compare.tiles = Some(waiting_tiles(&app, &paths, 1500));
        app.pump();
        let held = app.loader.as_ref().unwrap().held().previews.clone();
        for p in &paths[1..] {
            assert!(
                held.contains(&(p.clone(), 1500)),
                "{} not held",
                p.display()
            );
        }
        assert!(!held.contains(&(paths[0].clone(), 1500)), "uploaded");

        app.mode = ViewMode::Grid;
        app.pump();
        app.mode = ViewMode::Loupe;
        app.pump();
        let tiles = app.group_compare.tiles.as_ref().unwrap();
        let first = tiles.members[0].as_ref().unwrap();
        assert!(matches!(first.full, Full::None), "asks again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Leaving the Loupe for the Grid frees the Compare tile textures.
    /// Before, the mode-guard early return left a page of previews held for
    /// the whole Grid session.
    #[test]
    fn entering_the_grid_frees_the_compare_tiles() {
        let (mut app, dir, paths) = folder_app("compare-free-grid", 3);
        app.sel = Some(0);
        app.want = Some(paths[0].clone());
        app.mode = ViewMode::Loupe;
        app.group_compare.view = GroupView::Compare;
        app.group_compare.tiles = Some(waiting_tiles(&app, &paths, 1500));

        app.enter_grid();
        app.sync_compare_tiles();
        assert!(
            app.group_compare.tiles.is_none(),
            "the Compare tiles are freed on entering the Grid"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Changing the RAW tone curve forgets every Loupe decode, the fulls
    /// the Compare tiles wait on included, so they ask again rather than
    /// staying soft as failures.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_tone_curve_change_has_compare_tiles_ask_for_their_fulls_again() {
        let (mut app, dir, paths) = folder_app("compare-tone", 3);
        app.loader = Some(crate::jobs::loader::Loader::queue_only_for_test());
        app.mode = ViewMode::Loupe;
        app.group_compare.tiles = Some(waiting_tiles(&app, &paths, 1500));
        // The setting as it is, so no other test sees it change.
        app.set_apple_tone_curve(crate::decode::image_decode::apple_tone_curve());
        let tiles = app.group_compare.tiles.as_ref().unwrap();
        let first = tiles.members[0].as_ref().unwrap();
        assert!(matches!(first.full, Full::None), "asks again");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use crate::ui::UiAction;
    use std::time::{Duration, Instant};

    /// Photos 1 and 3 grouped with 1 as representative, shown in the Loupe.
    fn grouped_loupe(name: &str) -> (App, PathBuf, Vec<PathBuf>) {
        let (mut app, dir, paths) = folder_app(name, 6);
        group_photos(&mut app, &[1, 3], 1);
        app.select_single(1);
        app.enter_loupe();
        (app, dir, paths)
    }

    fn act(app: &mut App, action: UiAction) {
        app.apply_ui_actions(vec![action]);
    }

    fn rep_name(app: &App) -> std::ffi::OsString {
        app.shown_group().unwrap().1.unwrap().to_os_string()
    }

    /// C on 2 to 6 selected photos in no group compares them: their tiles,
    /// flags on a tile, no representative to set, and stepping to a photo
    /// outside them closes Compare.
    #[test]
    fn c_compares_a_selection_of_photos_in_no_group() {
        let (mut app, dir, paths) = folder_app("compare-any", 6);
        app.selected = std::collections::BTreeSet::from([0, 2, 4]);
        app.sel = Some(2);
        act(&mut app, UiAction::CompareStack);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.group_view(), GroupView::Compare);
        assert!(app.comparing_selection());
        assert_eq!(
            app.selected_path(),
            Some(paths[2].clone()),
            "the cursor's photo shows"
        );
        assert_eq!(app.selection_count(), 1, "a key acts on the shown photo");
        let chosen = vec![paths[0].clone(), paths[2].clone(), paths[4].clone()];
        assert_eq!(
            app.pane_members().map(|(m, rep)| (m.len(), rep)),
            Some((3, None))
        );
        assert_eq!(app.pickable(), Some(chosen.clone()), "no representative");

        app.flag_group_member(paths[4].clone(), Some(crate::sidecar::Flag::Reject));
        assert_eq!(app.flag_of(&paths[4]), Some(crate::sidecar::Flag::Reject));
        app.flag_group_member(paths[1].clone(), Some(crate::sidecar::Flag::Pick));
        assert_eq!(app.flag_of(&paths[1]), None, "not one of the compared");
        app.set_member_as_rep(paths[4].clone());
        assert!(app
            .folder_store
            .groups()
            .is_none_or(|g| g.group_of(paths[4].file_name().unwrap()).is_none()));

        app.select_single(1);
        app.load_selected();
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "a photo outside closes Compare"
        );
        assert!(app.group_compare.adhoc.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Compare on a selection takes the right panel from Info, and closing
    /// it puts the selection back, so C opens the same photos again.
    #[test]
    fn closing_a_selection_compare_restores_the_selection() {
        let (mut app, dir, _) = folder_app("compare-restore", 6);
        app.selected = std::collections::BTreeSet::from([1, 3]);
        app.sel = Some(1);
        app.side_page = crate::app::SidePage::Info;
        act(&mut app, UiAction::CompareStack);
        assert_eq!(app.rail_lit(), Some(crate::app::RailItem::GroupCompare));
        assert!(!app.info_open());
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        assert_eq!(app.group_view(), GroupView::Edit);
        assert_eq!(app.selected, std::collections::BTreeSet::from([1, 3]));
        act(&mut app, UiAction::CompareStack);
        assert!(app.comparing_selection(), "C opens the same photos again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rejecting a compared photo re-filters the Grid while Compare is open,
    /// so closing it must restore the surviving photos, not whatever now sits
    /// at the old cell indices.
    #[test]
    fn closing_a_selection_compare_after_a_reject_keeps_the_right_photos() {
        let (mut app, dir, paths) = folder_app("compare-restore-reject", 6);
        app.selected = std::collections::BTreeSet::from([1, 3, 4]);
        app.sel = Some(1);
        act(&mut app, UiAction::CompareStack);
        assert!(app.comparing_selection());

        // Reject one compared photo. The Grid's Not-Rejected filter drops it
        // and shifts every later cell down by one.
        app.flag_group_member(paths[4].clone(), Some(crate::sidecar::Flag::Reject));
        assert_eq!(app.visible.len(), 5, "the rejected photo left the grid");

        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        assert_eq!(app.group_view(), GroupView::Edit);
        assert_eq!(
            app.selected_paths(),
            vec![paths[1].clone(), paths[3].clone()],
            "the restored selection names the surviving photos"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stepping from a compared photo to one in a group compares the group
    /// and forgets the selection.
    #[test]
    fn stepping_to_a_grouped_photo_forgets_the_selection() {
        let (mut app, dir, paths) = folder_app("compare-to-group", 6);
        group_photos(&mut app, &[4, 5], 4);
        app.selected = std::collections::BTreeSet::from([0, 2]);
        app.sel = Some(0);
        act(&mut app, UiAction::CompareStack);
        assert!(app.comparing_selection());
        let pos = app.visible.iter().position(|&i| i == 4).unwrap();
        app.select_single(pos);
        app.load_selected();
        assert!(app.group_compare.adhoc.is_none());
        assert_eq!(app.group_view(), GroupView::Compare);
        assert!(app.pane_members().unwrap().0.contains(&paths[5]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c_on_more_than_six_photos_says_so_and_stays() {
        let (mut app, dir, _) = folder_app("compare-seven", 8);
        app.selected = (0..7).collect();
        app.sel = Some(0);
        act(&mut app, UiAction::CompareStack);
        assert_eq!(app.mode, ViewMode::Grid);
        assert_eq!(app.group_view(), GroupView::Edit);
        assert!(app.status_text().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_grouped_photo_opens_in_edit_without_tiles_and_compare_turns_the_pane_on() {
        let (mut app, dir, _) = grouped_loupe("group-view");
        assert_eq!(app.group_view(), GroupView::Edit);
        assert!(app.has_compare_set(), "the Edit/Compare toggle shows");
        assert!(app.group_compare.tiles.is_none(), "Edit loads no tiles");

        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        assert_eq!(app.group_view(), GroupView::Compare);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compare_opened_in_full_screen_stays_in_front() {
        use crate::app::{RailItem, SidePage};
        let (mut app, dir, _) = grouped_loupe("fullscreen-compare");
        app.side_page = SidePage::Info;
        app.toggle_fullscreen();
        act(&mut app, UiAction::ClickRail(RailItem::GroupCompare));
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert_eq!(
            app.rail_lit(),
            Some(RailItem::GroupCompare),
            "Info came back over it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compare_takes_develops_place_on_the_rail_and_needs_a_group() {
        use crate::app::{DevelopTab, RailItem};
        let (mut app, dir, _) = grouped_loupe("rail-compare");
        let group = || UiAction::ClickRail(RailItem::GroupCompare);
        let page = |tab| UiAction::ClickRail(RailItem::Develop(tab));

        act(&mut app, page(DevelopTab::Masks));
        act(&mut app, group());
        assert_eq!(app.group_view(), GroupView::Compare);
        assert_eq!(app.rail_lit(), Some(RailItem::GroupCompare));
        assert_eq!(app.develop_page_shown(), None, "Compare hides Develop");

        act(&mut app, group());
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "its own icon turns it off"
        );
        assert_eq!(app.rail_lit(), None, "and hides the panel");

        act(&mut app, group());
        act(&mut app, page(DevelopTab::Sliders));
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "a page icon turns it off"
        );
        assert_eq!(app.develop_page_shown(), Some(DevelopTab::Sliders));

        act(&mut app, group());
        act(&mut app, UiAction::Select(0));
        assert!(!app.has_compare_set());
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "a lone photo leaves Compare"
        );
        assert_eq!(app.develop_page_shown(), Some(DevelopTab::Sliders));

        act(&mut app, group());
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "no Compare outside a group"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ungrouped_photo_has_no_group_view_toggle() {
        let (mut app, dir, _) = grouped_loupe("group-view-single");
        act(&mut app, UiAction::Select(0));
        assert!(!app.has_compare_set());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pick(app: &mut App, path: &Path, how: PickHow) {
        let path = path.to_path_buf();
        act(app, UiAction::PickGroupTile { path, how });
    }

    fn picks(app: &App) -> Vec<PathBuf> {
        app.group_picks()
            .into_iter()
            .map(Path::to_path_buf)
            .collect()
    }

    /// `members` of a `photos`-photo folder grouped under `rep`, shown in
    /// the Loupe with the Compare pane open.
    fn compare(
        name: &str,
        photos: usize,
        members: &[usize],
        rep: usize,
    ) -> (App, PathBuf, Vec<PathBuf>) {
        let (mut app, dir, paths) = folder_app(name, photos);
        group_photos(&mut app, members, rep);
        let pos = app.visible.iter().position(|&i| i == rep).unwrap();
        app.select_single(pos);
        app.enter_loupe();
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        (app, dir, paths)
    }

    /// The shown group's members in its own order.
    fn member_order(app: &App) -> Vec<PathBuf> {
        let dir = app.open_dir().unwrap();
        app.shown_group()
            .unwrap()
            .0
            .iter()
            .map(|m| dir.join(m))
            .collect()
    }

    fn drain_delete(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.bulk_delete.is_some() {
            assert!(Instant::now() < deadline, "the delete batch never finished");
            app.poll_delete();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn in_playlist(app: &App, path: &Path) -> bool {
        app.playlist
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .any(|p| p == path)
    }

    #[test]
    fn a_tile_click_picks_without_changing_the_representative_until_set_as_rep() {
        let (mut app, dir, paths) = grouped_loupe("pick-then-set");
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );

        pick(&mut app, &paths[3], PickHow::Only);
        assert_eq!(picks(&app), vec![paths[3].clone()]);
        assert_eq!(rep_name(&app), paths[1].file_name().unwrap());
        assert_eq!(cells(&app), vec![0, 1, 2, 4, 5], "the cell keeps the rep");
        assert_eq!(
            app.want.as_ref(),
            Some(&paths[1]),
            "the Loupe keeps the rep"
        );

        act(&mut app, UiAction::SetMemberAsRep(paths[3].clone()));
        assert_eq!(rep_name(&app), paths[3].file_name().unwrap());
        assert_eq!(
            cells(&app),
            vec![0, 2, 3, 4, 5],
            "the cell shows the new rep"
        );
        assert_eq!(app.want.as_ref(), Some(&paths[3]), "the Loupe shows it");
        assert!(picks(&app).is_empty(), "setting it spends the pick");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plain_click_picks_only_that_tile_and_clicking_the_sole_pick_clears_it() {
        let (mut app, dir, paths) = compare("pick-only", 6, &[1, 2, 3, 4], 1);
        pick(&mut app, &paths[2], PickHow::Toggle);
        pick(&mut app, &paths[3], PickHow::Toggle);
        pick(&mut app, &paths[4], PickHow::Only);
        assert_eq!(picks(&app), vec![paths[4].clone()], "the others drop");
        pick(&mut app, &paths[4], PickHow::Only);
        assert!(picks(&app).is_empty(), "again clears it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_click_toggles_a_tile_and_the_picks_keep_the_groups_order() {
        let (mut app, dir, paths) = compare("pick-toggle", 6, &[1, 2, 3, 4], 1);
        pick(&mut app, &paths[4], PickHow::Toggle);
        pick(&mut app, &paths[2], PickHow::Toggle);
        assert_eq!(picks(&app), vec![paths[2].clone(), paths[4].clone()]);
        pick(&mut app, &paths[4], PickHow::Toggle);
        assert_eq!(picks(&app), vec![paths[2].clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_click_picks_the_run_from_the_anchor_across_pages_and_skips_the_rep() {
        let (mut app, dir, _) = compare("pick-range", 14, &(0..12).collect::<Vec<_>>(), 4);
        let order = member_order(&app);
        assert!(order.len() > COMPARE_PAGE, "the group spans pages");
        let rep = app.want.clone().unwrap();
        let without_rep = |run: &[PathBuf]| -> Vec<PathBuf> {
            run.iter().filter(|p| **p != rep).cloned().collect()
        };

        pick(&mut app, &order[1], PickHow::Only);
        act(&mut app, UiAction::ComparePage(1));
        pick(&mut app, &order[11], PickHow::Range);
        assert!(order[1..=11].contains(&rep));
        assert_eq!(picks(&app), without_rep(&order[1..=11]));

        pick(&mut app, &order[0], PickHow::Range);
        assert_eq!(
            picks(&app),
            without_rep(&order[0..=1]),
            "a second Shift-click replaces the run from the same anchor"
        );

        pick(&mut app, &order[8], PickHow::Toggle);
        pick(&mut app, &order[6], PickHow::Range);
        assert_eq!(
            picks(&app),
            without_rep(&order[6..=8]),
            "Cmd-click moved the anchor"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_click_with_no_anchor_picks_just_that_tile() {
        let (mut app, dir, paths) = compare("pick-range-first", 6, &[1, 2, 3, 4], 1);
        pick(&mut app, &paths[3], PickHow::Range);
        assert_eq!(picks(&app), vec![paths[3].clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_representative_is_never_picked() {
        let (mut app, dir, paths) = compare("pick-rep", 6, &[1, 2, 3], 1);
        pick(&mut app, &paths[2], PickHow::Only);
        pick(&mut app, &paths[1], PickHow::Toggle);
        pick(&mut app, &paths[1], PickHow::Range);
        assert_eq!(
            picks(&app),
            vec![paths[2].clone()],
            "Cmd and Shift on it do nothing"
        );
        pick(&mut app, &paths[1], PickHow::Only);
        assert!(
            picks(&app).is_empty(),
            "a plain click on it clears the picks"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_as_rep_names_a_shown_member_other_than_the_representative() {
        let (mut app, dir, paths) = compare("set-rep-one", 6, &[1, 2, 3], 1);
        act(&mut app, UiAction::SetMemberAsRep(paths[4].clone()));
        assert_eq!(
            rep_name(&app),
            paths[1].file_name().unwrap(),
            "not in the group"
        );

        pick(&mut app, &paths[2], PickHow::Toggle);
        act(&mut app, UiAction::SetMemberAsRep(paths[3].clone()));
        assert_eq!(
            rep_name(&app),
            paths[3].file_name().unwrap(),
            "no pick needed"
        );
        assert!(picks(&app).is_empty(), "and the picks clear");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_two_picks_asks_first_then_trashes_exactly_those_and_the_group_shrinks() {
        let (mut app, dir, paths) = compare("delete-picks", 6, &[1, 2, 3, 5], 1);
        pick(&mut app, &paths[2], PickHow::Only);
        pick(&mut app, &paths[3], PickHow::Range);
        act(&mut app, UiAction::RequestDeletePicks);
        let (kind, prompt) = app.pending_bulk_prompt().expect("the confirm opens");
        assert_eq!(kind, crate::ui::BulkKind::Delete);
        assert_eq!(prompt, (crate::i18n::t().confirm_delete)(2));
        assert!(
            paths.iter().all(|p| p.exists()),
            "nothing goes before the confirm"
        );

        act(&mut app, UiAction::ConfirmPending);
        drain_delete(&mut app);
        let exists: Vec<bool> = paths.iter().map(|p| p.exists()).collect();
        assert_eq!(exists, [true, true, false, false, true, true]);
        assert!(!in_playlist(&app, &paths[2]) && !in_playlist(&app, &paths[3]));
        assert_eq!(member_order(&app), vec![paths[1].clone(), paths[5].clone()]);
        assert_eq!(rep_name(&app), paths[1].file_name().unwrap());
        assert_eq!(
            app.want.as_ref(),
            Some(&paths[1]),
            "the Loupe keeps the rep"
        );
        assert!(picks(&app).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tiles_delete_asks_first_then_trashes_only_that_member() {
        let (mut app, dir, paths) = compare("delete-member", 6, &[1, 2, 3], 1);
        pick(&mut app, &paths[2], PickHow::Only);
        act(&mut app, UiAction::DeleteMember(paths[1].clone()));
        assert!(
            app.pending_bulk_prompt().is_none(),
            "never the representative"
        );

        act(&mut app, UiAction::DeleteMember(paths[3].clone()));
        let (_, prompt) = app.pending_bulk_prompt().expect("the confirm opens");
        assert_eq!(prompt, (crate::i18n::t().confirm_delete)(1));
        act(&mut app, UiAction::ConfirmPending);
        drain_delete(&mut app);
        let exists: Vec<bool> = paths.iter().map(|p| p.exists()).collect();
        assert_eq!(
            exists,
            [true, true, true, false, true, true],
            "not the old pick"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_every_member_but_the_rep_dissolves_the_group() {
        let (mut app, dir, paths) = compare("delete-picks-all", 4, &[1, 2], 1);
        pick(&mut app, &paths[2], PickHow::Only);
        act(&mut app, UiAction::RequestDeletePicks);
        act(&mut app, UiAction::ConfirmPending);
        drain_delete(&mut app);
        assert!(!paths[2].exists() && paths[1].exists());
        assert!(!app.has_compare_set());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelling_the_delete_trashes_nothing_and_keeps_the_picks() {
        let (mut app, dir, paths) = compare("delete-picks-cancel", 6, &[1, 2, 3], 1);
        pick(&mut app, &paths[2], PickHow::Toggle);
        pick(&mut app, &paths[3], PickHow::Toggle);
        act(&mut app, UiAction::RequestDeletePicks);
        act(&mut app, UiAction::CancelPending);
        assert!(app.pending_confirm.is_none());
        assert!(app.bulk_delete.is_none());
        assert!(paths.iter().all(|p| p.exists()));
        assert_eq!(member_order(&app).len(), 3);
        assert_eq!(picks(&app), vec![paths[2].clone(), paths[3].clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_delete_key_with_picks_asks_to_trash_the_picks_not_the_shown_photo() {
        use winit::keyboard::KeyCode;
        let (mut app, dir, paths) = compare("delete-key-picks", 6, &[1, 2, 3], 1);
        app.handle_key(KeyCode::Delete);
        assert_eq!(
            app.pending_confirm,
            Some(PendingConfirm::Bulk(crate::ui::BulkKind::Delete)),
            "no picks, the shown photo's own Delete"
        );
        act(&mut app, UiAction::CancelPending);

        pick(&mut app, &paths[2], PickHow::Toggle);
        pick(&mut app, &paths[3], PickHow::Toggle);
        app.handle_key(KeyCode::Delete);
        assert_eq!(app.pending_confirm, Some(PendingConfirm::DeletePicks));
        let (_, prompt) = app.pending_bulk_prompt().unwrap();
        assert_eq!(prompt, (crate::i18n::t().confirm_delete)(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    #[test]
    fn apple_photos_picks_go_once_macos_says_yes_and_stay_picked_when_it_says_no() {
        use crate::app::apple_photos::tests::{browsing, until};
        use crate::apple_photos::kit;
        use winit::keyboard::KeyCode;
        let _turn = kit::only(&[
            ("AAAAAAAA-1/L0/001", "IMG_1.JPG", 20_000),
            ("BBBBBBBB-2/L0/001", "IMG_2.JPG", 20_001),
            ("CCCCCCCC-3/L0/001", "IMG_3.JPG", 20_002),
            ("DDDDDDDD-4/L0/001", "IMG_4.JPG", 20_003),
            ("EEEEEEEE-5/L0/001", "IMG_5.JPG", 20_004),
        ]);
        let left = || -> Vec<String> {
            let photos = &kit::library().photos;
            photos.iter().map(|p| p.name.clone()).collect()
        };
        let mut app = browsing(5);
        let named = |name: &str| {
            let entries = app.playlist.as_ref().unwrap().entries().iter();
            let shown = |p: &PathBuf| crate::apple_photos::display_name(p);
            let found = entries
                .enumerate()
                .find(|(_, p)| shown(p).as_deref() == Some(name));
            found.map(|(i, p)| (i, p.clone())).unwrap()
        };
        let [one, two, three, four] =
            ["IMG_1.JPG", "IMG_2.JPG", "IMG_3.JPG", "IMG_4.JPG"].map(named);
        group_photos(&mut app, &[one.0, two.0, three.0, four.0], one.0);
        let pos = app.visible.iter().position(|&i| i == one.0).unwrap();
        app.select_single(pos);
        app.enter_loupe();
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        pick(&mut app, &two.1, PickHow::Toggle);
        pick(&mut app, &three.1, PickHow::Toggle);

        kit::library().allow_delete = false;
        app.handle_key(KeyCode::Delete);
        assert!(!app.confirm_open(), "no dialog of our own");
        assert!(app.bulk_delete_running());
        until(&mut app, "macOS says no", |a| !a.bulk_delete_running());
        assert_eq!(left().len(), 5);
        assert_eq!(picks(&app), vec![two.1.clone(), three.1.clone()]);

        kit::library().allow_delete = true;
        app.handle_key(KeyCode::Delete);
        until(&mut app, "the picks go", |a| !a.bulk_delete_running());
        assert_eq!(left(), ["IMG_1.JPG", "IMG_4.JPG", "IMG_5.JPG"]);
        assert!(picks(&app).is_empty());
        let (shown, _) = app.pane_members().unwrap();
        assert_eq!(shown, vec![one.1.clone(), four.1.clone()]);

        act(&mut app, UiAction::DeleteMember(one.1));
        assert!(!app.bulk_delete_running(), "never the representative");
        act(&mut app, UiAction::DeleteMember(four.1));
        assert!(!app.confirm_open(), "a tile's Delete does not ask either");
        until(&mut app, "the tile's photo goes", |a| {
            !a.bulk_delete_running()
        });
        assert_eq!(left(), ["IMG_1.JPG", "IMG_5.JPG"]);
    }

    #[test]
    fn the_toolbar_rates_the_picks_not_the_shown_photo() {
        let (mut app, dir, paths) = compare("rate-picks", 6, &[1, 2, 3, 4], 1);
        pick(&mut app, &paths[2], PickHow::Toggle);
        pick(&mut app, &paths[4], PickHow::Toggle);
        act(&mut app, UiAction::SetRating(3));
        assert!(app.pending_bulk_prompt().is_none(), "it does not ask");
        let ratings: Vec<u8> = paths.iter().map(|p| app.member_rating(p)).collect();
        assert_eq!(ratings, [0, 0, 3, 0, 3, 0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rating_and_flagging_one_pick_marks_the_pick_not_the_shown_photo() {
        let (mut app, dir, paths) = compare("rate-one-pick", 6, &[1, 2, 3, 4], 1);
        pick(&mut app, &paths[3], PickHow::Toggle);
        act(&mut app, UiAction::SetRating(2));
        act(
            &mut app,
            UiAction::SetFlag(Some(crate::sidecar::Flag::Pick)),
        );
        let ratings: Vec<u8> = paths.iter().map(|p| app.member_rating(p)).collect();
        assert_eq!(ratings, [0, 0, 0, 2, 0, 0]);
        assert_eq!(app.flag_of(&paths[3]), Some(crate::sidecar::Flag::Pick));
        assert_eq!(app.flag_of(&paths[1]), None, "the shown photo is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_adjustment_with_one_pick_copies_from_that_pick() {
        let (mut app, dir, paths) = compare("copy-pick", 6, &[1, 2, 3], 1);
        pick(&mut app, &paths[3], PickHow::Only);
        act(&mut app, UiAction::CopySettings);
        act(&mut app, UiAction::CommitCopySettings);
        assert_eq!(
            app.copied_settings.as_ref().map(|c| &c.path),
            Some(&paths[3])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_picks_clear_when_the_loupe_moves_to_another_photo_or_leaves_compare() {
        let (mut app, dir, paths) = grouped_loupe("pick-clears");
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        pick(&mut app, &paths[3], PickHow::Only);

        act(&mut app, UiAction::Select(0));
        act(&mut app, UiAction::Select(1));
        assert!(picks(&app).is_empty(), "another photo drops the picks");

        pick(&mut app, &paths[3], PickHow::Only);
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        assert!(picks(&app).is_empty(), "leaving Compare drops the picks");

        pick(&mut app, &paths[3], PickHow::Only);
        app.mode = ViewMode::Grid;
        assert!(picks(&app).is_empty(), "the grid has no pane to pick in");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rate(app: &mut App, path: &Path, stars: u8) {
        let path = path.to_path_buf();
        act(app, UiAction::RateGroupMember { path, stars });
    }

    #[test]
    fn a_tiles_stars_rate_that_member_and_leave_the_shown_photo_and_picks_alone() {
        let (mut app, dir, paths) = compare("rate-member", 6, &[1, 2, 3], 1);
        pick(&mut app, &paths[2], PickHow::Only);
        rate(&mut app, &paths[3], 4);
        assert_eq!(app.member_rating(&paths[3]), 4);
        assert_eq!(app.selected_rating(), 0, "the shown rep is unrated");
        assert_eq!(picks(&app), vec![paths[2].clone()], "the picks stay");
        assert_eq!(app.want.as_ref(), Some(&paths[1]), "the Loupe stays put");

        rate(&mut app, &paths[1], 2);
        assert_eq!(app.selected_rating(), 2, "the rep's tile rates the rep");
        rate(&mut app, &paths[3], 0);
        assert_eq!(app.member_rating(&paths[3]), 0, "0 clears");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tile_rating_names_only_a_member_of_the_shown_group_in_compare() {
        let (mut app, dir, paths) = compare("rate-outsider", 6, &[1, 2, 3], 1);
        rate(&mut app, &paths[4], 3);
        assert_eq!(app.member_rating(&paths[4]), 0, "not in the group");
        act(
            &mut app,
            UiAction::ClickRail(crate::app::RailItem::GroupCompare),
        );
        rate(&mut app, &paths[2], 3);
        assert_eq!(app.member_rating(&paths[2]), 0, "the pane is closed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tiles_flags_flag_only_a_member_of_the_shown_group() {
        use crate::sidecar::Flag;
        let (mut app, dir, paths) = compare("flag-member", 6, &[1, 2, 3], 1);
        let flag = |app: &mut App, path: &Path, flag| {
            let path = path.to_path_buf();
            act(app, UiAction::FlagGroupMember { path, flag });
        };
        flag(&mut app, &paths[3], Some(Flag::Pick));
        assert_eq!(app.member_flag(&paths[3]), Some(Flag::Pick));
        assert_eq!(app.want.as_ref(), Some(&paths[1]), "the Loupe stays put");
        flag(&mut app, &paths[3], None);
        assert_eq!(app.member_flag(&paths[3]), None, "None clears");
        flag(&mut app, &paths[4], Some(Flag::Pick));
        assert_eq!(app.member_flag(&paths[4]), None, "not in the group");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_panes_flag_filter_hides_rejected_tiles_by_default() {
        use crate::navigation::FlagFilter;
        use crate::sidecar::Flag;
        let (mut app, dir, paths) = compare("flag-pane", 6, &[1, 2, 3], 1);
        let shown = |app: &App| app.pane_members().unwrap().0;
        assert_eq!(shown(&app).len(), 3);
        act(
            &mut app,
            UiAction::FlagGroupMember {
                path: paths[3].clone(),
                flag: Some(Flag::Reject),
            },
        );
        assert!(
            !shown(&app).contains(&paths[3]),
            "Not Rejected is the default"
        );
        act(
            &mut app,
            UiAction::SetCompareFlagFilter(FlagFilter::Rejected),
        );
        assert_eq!(shown(&app), vec![paths[3].clone()]);
        assert_eq!(
            app.flag_filter(),
            crate::navigation::FlagSet::NOT_REJECTED,
            "the grid keeps its own filter"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn set_score(app: &mut App, path: &Path, value: u8) {
        let score = crate::scoring::quality::QualityScore {
            value,
            basis: crate::scoring::quality::Basis::TechnicalOnly,
            base: None,
            deductions: Vec::new(),
        };
        app.folder_store.update(
            path,
            crate::persist::folder_store::Patch::Score(crate::sidecar::StoredScore {
                score,
                edits: 0,
            }),
        );
    }

    #[test]
    fn the_pane_orders_members_highest_score_first_and_unscored_last() {
        let (mut app, dir, paths) = compare("pane-order", 6, &[1, 2, 3, 4], 1);
        set_score(&mut app, &paths[2], 40);
        set_score(&mut app, &paths[4], 80);
        set_score(&mut app, &paths[1], 40);
        let (order, _) = app.pane_members().unwrap();
        assert_eq!(
            order,
            [&paths[1], &paths[4], &paths[2], &paths[3]].map(|p| p.clone()),
            "the rep leads, then score, and a tie keeps the group's order"
        );

        pick(&mut app, &paths[4], PickHow::Only);
        pick(&mut app, &paths[2], PickHow::Range);
        assert_eq!(
            picks(&app),
            vec![paths[4].clone(), paths[2].clone()],
            "Shift-click runs in the pane's order and skips the rep"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_stack_has_no_representative_and_opens_in_compare_until_it_has_one() {
        let (mut app, dir, paths) = folder_app("group-no-rep", 6);
        app.select_single(3);
        act(&mut app, UiAction::SelectToggle(1));
        act(&mut app, UiAction::SelectToggle(2));
        app.group_selected();
        let rep = |app: &App| {
            let groups = app.folder_store.groups().unwrap();
            let g = groups.get(groups.group_of(paths[1].file_name().unwrap()).unwrap());
            g.unwrap().rep().cloned()
        };
        assert_eq!(rep(&app), None, "grouping chooses no representative");
        assert_eq!(cells(&app), vec![0, 1, 4, 5], "the first member covers it");

        app.select_single(1);
        app.enter_loupe();
        assert_eq!(app.group_view(), GroupView::Compare);
        assert_eq!(app.want.as_ref(), Some(&paths[1]));
        assert_eq!(app.compare_rep(), None);

        act(&mut app, UiAction::SetMemberAsRep(paths[2].clone()));
        assert_eq!(rep(&app).as_deref(), paths[2].file_name());
        app.enter_grid();
        assert_eq!(
            cells(&app),
            vec![0, 2, 4, 5],
            "the representative covers it"
        );
        app.enter_loupe();
        assert_eq!(
            app.group_view(),
            GroupView::Edit,
            "a chosen rep opens to edit"
        );
        assert_eq!(app.want.as_ref(), Some(&paths[2]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each stack's member names, in a stable order.
    fn stacks(app: &App) -> Vec<Vec<String>> {
        let mut all: Vec<Vec<String>> = app
            .folder_store
            .groups()
            .map(|groups| {
                groups
                    .iter()
                    .map(|(_, g)| {
                        g.members()
                            .iter()
                            .map(|m| m.to_string_lossy().into_owned())
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        all.sort();
        all
    }

    #[test]
    fn grouping_undoes_and_redoes() {
        let (mut app, dir, paths) = folder_app("group-undo", 4);
        let names: Vec<String> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        app.selected = std::collections::BTreeSet::from([1, 2]);
        app.sel = Some(1);
        app.group_selected();
        let grouped = stacks(&app);
        assert_eq!(grouped, vec![vec![names[1].clone(), names[2].clone()]]);

        assert_eq!(app.undo_edit(), 1);
        assert!(stacks(&app).is_empty());
        assert_eq!(cells(&app), vec![0, 1, 2, 3], "the grid lays out again");
        assert_eq!(app.redo_edit(), 1);
        assert_eq!(stacks(&app), grouped);
        assert_eq!(app.undo_edit(), 1);
        assert!(stacks(&app).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_representative_and_an_ungroup_undo_in_order() {
        let (mut app, dir, paths) = folder_app("group-undo-rep", 4);
        app.selected = std::collections::BTreeSet::from([1, 2]);
        app.sel = Some(1);
        app.group_selected();
        let rep = |app: &App| {
            let groups = app.folder_store.groups().unwrap();
            let g = groups.get(groups.group_of(paths[1].file_name().unwrap()).unwrap());
            g.unwrap().rep().cloned()
        };
        app.set_group_rep(&paths[2]);
        assert_eq!(rep(&app).as_deref(), paths[2].file_name());

        app.select_single(1);
        app.ungroup_selected();
        assert!(stacks(&app).is_empty());

        app.undo_edit();
        assert_eq!(
            rep(&app).as_deref(),
            paths[2].file_name(),
            "the ungroup comes back with its representative"
        );
        app.undo_edit();
        assert_eq!(rep(&app), None);
        assert_eq!(stacks(&app).len(), 1);
        app.redo_edit();
        assert_eq!(rep(&app).as_deref(), paths[2].file_name());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undoing_a_group_that_absorbed_photos_restores_the_old_stack() {
        let (mut app, dir, paths) = folder_app("group-undo-absorb", 4);
        let name = |i: usize| paths[i].file_name().unwrap().to_string_lossy().into_owned();
        app.selected = std::collections::BTreeSet::from([0, 1]);
        app.sel = Some(0);
        app.group_selected();
        let first = stacks(&app);
        assert_eq!(first, vec![vec![name(0), name(1)]]);

        // A burst can overlap a stack: the new group takes photo 1, and the
        // old one drops to a single photo and goes.
        let overlap =
            crate::persist::groups::Group::new(vec![name(1).into(), name(2).into()], None).unwrap();
        let writes = app
            .folder_store
            .groups()
            .unwrap()
            .create(overlap, web_time::SystemTime::now());
        assert!(app.apply_group_writes(writes));
        assert_eq!(stacks(&app), vec![vec![name(1), name(2)]]);

        app.undo_edit();
        assert_eq!(stacks(&app), first, "the old stack is whole again");
        app.undo_edit();
        assert!(stacks(&app).is_empty());
        app.redo_edit();
        app.redo_edit();
        assert_eq!(stacks(&app), vec![vec![name(1), name(2)]]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_undone_group_leaves_out_photos_trashed_since() {
        let (mut app, dir, paths) = folder_app("group-undo-trashed", 4);
        app.selected = std::collections::BTreeSet::from([0, 1, 2]);
        app.sel = Some(0);
        app.group_selected();
        app.undo_edit();
        // The photo leaves the folder while the step waits in the redo stack.
        std::fs::remove_file(&paths[2]).unwrap();
        app.playlist = Some(crate::navigation::Playlist::from_dir(&dir));
        app.redo_edit();
        let names = |ps: &[PathBuf]| -> Vec<String> {
            ps.iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(stacks(&app), vec![names(&paths[..2])]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expanded_stack_opens_its_member_in_edit() {
        let (mut app, dir, _) = folder_app("group-no-rep-open", 4);
        app.selected = std::collections::BTreeSet::from([1, 2]);
        app.sel = Some(1);
        app.group_selected();
        app.select_single(1);
        app.toggle_stack(1);
        app.enter_loupe();
        assert_eq!(app.group_view(), GroupView::Edit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crop_px_covers_the_uv_in_whole_pixels_inside_the_image() {
        let r = |x0, y0, x1, y1| egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
        assert_eq!(
            crop_px(4000, 3000, r(0.25, 0.5, 0.5, 1.0)),
            Some((1000, 1500, 1000, 1500))
        );
        assert_eq!(
            crop_px(100, 100, r(-0.2, -0.1, 1.3, 1.2)),
            Some((0, 0, 100, 100))
        );
        assert_eq!(
            crop_px(100, 100, r(1.0, 1.0, 1.0, 1.0)),
            Some((99, 99, 1, 1))
        );
        assert_eq!(
            crop_px(10, 10, r(0.31, 0.31, 0.31, 0.31)),
            Some((3, 3, 1, 1))
        );
    }

    /// A decode with no pixels, or fewer bytes than its size says, has
    /// nothing to cut and must not panic.
    #[test]
    fn an_empty_or_short_decode_has_no_crop() {
        let all = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        assert_eq!(crop_px(0, 10, all), None);
        assert_eq!(crop_px(10, 0, all), None);

        let short = DecodedImage::new_tracked(DecodedImageFields {
            width: 4,
            height: 4,
            rgba: vec![0; 4 * 4 * 4 - 1],
            pixel_format: crate::decode::image_decode::PixelFormat::Srgb8,
        });
        assert!(crop_image(&short, (0, 0, 4, 4)).is_none());
        assert!(crop_image(&short, (1, 1, 2, 2)).is_some());
    }
}
