use super::*;
use std::path::Path;

use crate::app::GRID_CELL_PT;
use crate::app::{App, GridScroll, Region};

/// The left sidebar: the folder tree, one root per added folder.
pub(super) fn draw_left_panel(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let content_width = app
        .folder_roots()
        .iter()
        .map(|root| folder_content_width(ui, app, root, 0, &font))
        .fold(0.0, f32::max);
    let panel_width = (content_width + 24.0)
        .max(220.0)
        .min((ui.available_width() - 96.0).max(220.0));
    let panel = egui::Panel::left("folders")
        .resizable(false)
        .exact_size(panel_width)
        .show_inside(ui, |ui| folder_list(ui, app, out));
    tour::anchor(ui.ctx(), tour::TourStep::Folders, panel.response.rect);
}

/// The Folders panel's body: Open Folder before there is any folder, or Add
/// Folder over the folder tree, both flush left.
pub(super) fn folder_list(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = crate::i18n::t();
    ui.add_space(font_size::px(ui.style(), form::ROW_GAP));
    let pending = app.folder_pick_pending();
    let pick = |ui: &mut egui::Ui, out: &mut FrameOutput, label, role, tip| {
        let b = form::Button {
            label: if pending { t.opening } else { label },
            role,
            enabled: !pending,
        };
        let tip = crate::i18n::keys(tip);
        if form::button(ui, &b)
            .on_hover_text(tip.as_ref())
            .on_disabled_hover_text(tip.as_ref())
            .clicked()
        {
            out.actions.push(UiAction::PickFolder);
        }
    };
    let apple_photos = |ui: &mut egui::Ui, out: &mut FrameOutput| {
        if !crate::app::apple_photos::AVAILABLE {
            return;
        }
        ui.add_space(font_size::px(ui.style(), form::ROW_GAP));
        let b = form::Button {
            label: t.apple_photos,
            role: form::Role::Cancel,
            enabled: !pending,
        };
        if form::button(ui, &b)
            .on_hover_text(t.apple_photos_tip)
            .clicked()
        {
            out.actions.push(UiAction::OpenApplePhotos);
        }
    };
    if app.folder_roots().is_empty() {
        pick(
            ui,
            out,
            t.open_folder,
            form::Role::Primary,
            t.open_folder_tip,
        );
        apple_photos(ui, out);
        return;
    }
    pick(ui, out, t.add_folder, form::Role::Cancel, t.add_folder_tip);
    apple_photos(ui, out);
    ui.add_space(font_size::px(ui.style(), form::ROW_GAP));
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for root in app.folder_roots() {
                folder_node(ui, app, root, 0, out);
            }
        });
}

/// Width of the widest visible folder row, measured in the body font that
/// `selectable_label` uses. The sidebar sizes itself to this.
fn folder_content_width(
    ui: &egui::Ui,
    app: &App,
    path: &Path,
    depth: usize,
    font: &egui::FontId,
) -> f32 {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let text_width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(name, font.clone(), egui::Color32::WHITE)
            .size()
            .x
    });
    let step = disclosure_w(ui.style());
    let gap = ui.spacing().item_spacing.x;
    let own_width =
        depth as f32 * step + step + folder_glyph_w(ui.style()) + 2.0 * gap + text_width;
    if app.is_expanded(path) {
        app.subdirs(path)
            .iter()
            .map(|child| folder_content_width(ui, app, child, depth + 1, font))
            .fold(own_width, f32::max)
    } else {
        own_width
    }
}

pub(super) fn draw_grid(ui: &mut egui::Ui, app: &mut App, out: &mut FrameOutput) {
    let sel = app.sel();

    let panel = egui::CentralPanel::default().show_inside(ui, |ui| {
        let cell = GRID_CELL_PT;
        let spacing = ui.spacing().item_spacing.x;
        // Leave room for the scrollbar, which narrows the scroll area's inner
        // width after `cols` is fixed.
        let avail = (ui.available_width() - 16.0).max(cell);
        let cols = ((avail + spacing) / (cell + spacing)).floor().max(1.0) as usize;
        app.set_grid_cols(cols);

        let len = app.visible_len();
        if len == 0
            && (app.filter().is_some()
                || app.eyes_filter_on()
                || app.search_ranks().is_some()
                || app.on_results())
        {
            no_matches(ui, app, out);
            return;
        }
        let rows = len.div_ceil(cols);
        // Build only the rows in view. Loading every thumbnail of a large
        // folder runs out of memory.
        let scroll_to = app.take_grid_scroll();
        let mut grid_scroll = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("grid_scroll");
        // Last frame's scroll offset and viewport height, for keeping a newly
        // selected photo in view.
        let (mut offset, view_h) = viewport(ui.ctx());
        let start = match scroll_to {
            Some(GridScroll::Top) => Some(0.0),
            Some(GridScroll::To(y)) => Some(y),
            Some(GridScroll::ToCursor) | None => None,
        };
        if let Some(y) = start {
            offset = y;
            grid_scroll = grid_scroll.scroll_offset(egui::vec2(0.0, y));
        }
        // Scroll only when the selection changes, and only as far as brings
        // its row into view, so it doesn't fight manual scrolling.
        if let Some(sel) = sel.filter(|_| view_h > 0.0) {
            let last_sel_id = egui::Id::new("grid_last_sel");
            let prev_sel = ui.ctx().data(|d| d.get_temp::<usize>(last_sel_id));
            ui.ctx().data_mut(|d| d.insert_temp(last_sel_id, sel));
            let follow = match scroll_to {
                Some(GridScroll::ToCursor) => true,
                Some(GridScroll::To(_)) => false,
                Some(GridScroll::Top) | None => prev_sel != Some(sel),
            };
            if follow {
                let row_h = cell + ui.spacing().item_spacing.y;
                let top = (sel / cols) as f32 * row_h;
                let bottom = top + cell;
                let target = if top < offset {
                    Some(top)
                } else if bottom > offset + view_h {
                    Some(bottom - view_h)
                } else {
                    None
                };
                if let Some(target) = target {
                    grid_scroll = grid_scroll.scroll_offset(egui::vec2(0.0, target.max(0.0)));
                }
            }
        }
        let output = grid_scroll.show_rows(ui, cell, rows, |ui, row_range| {
            let start = row_range.start * cols;
            let end = (row_range.end * cols).min(len);
            app.set_visible_grid_range(start, end);
            for row in row_range {
                ui.horizontal(|ui| {
                    for col in 0..cols {
                        let pos = row * cols + col;
                        if pos < len {
                            grid_cell(ui, app, pos, cell, sel, out);
                        }
                    }
                });
            }
        });
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                viewport_id(),
                (output.state.offset.y, output.inner_rect.height()),
            )
        });
    });
    tour::anchor(ui.ctx(), tour::TourStep::Content, panel.response.rect);
}

fn viewport_id() -> egui::Id {
    egui::Id::new("grid_viewport")
}

/// The Grid's scroll offset and viewport height last frame.
fn viewport(ctx: &egui::Context) -> (f32, f32) {
    ctx.data(|d| d.get_temp(viewport_id())).unwrap_or_default()
}

/// How far down the Grid was scrolled last frame.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn grid_offset(ctx: &egui::Context) -> f32 {
    viewport(ctx).0
}

/// Stands in for a grid the filters emptied, so it doesn't read as a folder
/// with no photos.
fn no_matches(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = crate::i18n::t();
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.35);
        // A search's page with photos in it is empty only for its filters.
        let filtered = app.on_results() && app.total_photos() > 0;
        // A search can't match a photo it has not looked at, so with some of
        // those the filter is not what to blame.
        let unindexed = match app.on_results() {
            true => 0,
            false => app.search_unindexed().len(),
        };
        let show_all = match app.on_results() && !filtered {
            true => t.clear_search,
            false => t.show_all_photos,
        };
        let why = match unindexed {
            0 if app.on_results() && !filtered => t.no_search_matches.to_string(),
            0 => t.no_filter_matches.to_string(),
            n => (t.n_not_indexed)(n),
        };
        ui.label(egui::RichText::new(why).size(font_size::px(ui.style(), 16.0)));
        ui.add_space(8.0);
        #[cfg(not(target_arch = "wasm32"))]
        if unindexed > 0 && app.index_progress().is_none() {
            if ui.button(t.index_unindexed).clicked() {
                out.actions.push(UiAction::IndexUnindexed);
            }
            ui.add_space(8.0);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if app.search_text().is_some() && super::search::without_model(app).is_some() {
            super::search::get_model(ui, app, out);
            ui.add_space(8.0);
        }
        if ui.button(show_all).clicked() {
            #[cfg(not(target_arch = "wasm32"))]
            if app.search_text().is_some() && !filtered {
                out.actions.push(UiAction::Search(String::new()));
            }
            out.actions.push(UiAction::SetFilter(None));
            out.actions
                .push(UiAction::SetFlagFilter(crate::navigation::FlagSet::ALL));
            if !app.label_filter().is_empty() {
                out.actions.push(UiAction::SetLabelFilter(Vec::new()));
            }
            if app.eyes_filter_on() {
                out.actions.push(UiAction::ToggleEyesClosed);
            }
        }
    });
}

/// The chevron cell's width, which is also one level of folder indent.
fn disclosure_w(style: &egui::Style) -> f32 {
    font_size::px(style, 14.0)
}

/// The folder icon's width.
fn folder_glyph_w(style: &egui::Style) -> f32 {
    font_size::px(style, 13.0)
}

/// Paint the open/close chevron of a folder that has subfolders. It is drawn,
/// not text, because egui's built-in fonts lack the glyphs, and fonts that
/// have them place them off the folder name's baseline.
fn disclosure_chevron(ui: &mut egui::Ui, expanded: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(disclosure_w(ui.style()), ui.spacing().interact_size.y),
        egui::Sense::click(),
    );
    let c = rect.center();
    let r = font_size::px(ui.style(), 3.5);
    let points = if expanded {
        vec![
            egui::pos2(c.x - r, c.y - r * 0.5),
            egui::pos2(c.x, c.y + r * 0.5),
            egui::pos2(c.x + r, c.y - r * 0.5),
        ]
    } else {
        vec![
            egui::pos2(c.x - r * 0.5, c.y - r),
            egui::pos2(c.x + r * 0.5, c.y),
            egui::pos2(c.x - r * 0.5, c.y + r),
        ]
    };
    let color = if response.hovered() {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    ui.painter().add(egui::Shape::line(
        points,
        egui::Stroke::new(font_size::px(ui.style(), 1.3), color),
    ));
    response
}

/// Paint a small, quiet folder icon: a faint body with a thin outline and a
/// tab. It doubles as part of the row's click target.
fn folder_glyph(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(folder_glyph_w(ui.style()), ui.spacing().interact_size.y),
        egui::Sense::click(),
    );
    let c = rect.center();
    let w = folder_glyph_w(ui.style());
    let h = font_size::px(ui.style(), 10.0);
    let tab = font_size::px(ui.style(), 2.5);
    let weak = ui.visuals().weak_text_color();
    let left = c.x - w / 2.0;
    let top = c.y - h / 2.0;
    let painter = ui.painter();
    painter.rect_filled(
        egui::Rect::from_min_size(egui::pos2(left, top), egui::vec2(w * 0.42, tab + 1.0)),
        1.0,
        weak.gamma_multiply(0.5),
    );
    let body = egui::Rect::from_min_max(egui::pos2(left, top + tab), egui::pos2(left + w, top + h));
    painter.rect_filled(body, 1.5, weak.gamma_multiply(0.18));
    painter.rect_stroke(
        body,
        1.5,
        egui::Stroke::new(1.0f32, weak.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
    response
}

/// Why a missing root greys out: natively an unplugged drive, on the web
/// a folder this browser no longer keeps access to.
fn missing_tip(folder: &str) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    return (crate::i18n::t().folder_missing)(folder);
    #[cfg(target_arch = "wasm32")]
    return (crate::i18n::t().folder_not_kept)(folder);
}

/// One folder row. Recurses into expanded folders. A root's row also has a
/// right-click menu to remove it, and a root that isn't there right now is
/// greyed out and doesn't open.
fn folder_node(ui: &mut egui::Ui, app: &App, path: &Path, depth: usize, out: &mut FrameOutput) {
    let selected = !app.on_results() && app.folder_sel().as_deref() == Some(path);
    let row = ui.horizontal(|ui| {
        ui.add_space(depth as f32 * disclosure_w(ui.style()));
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        if depth == 0 && app.is_missing_root(path) {
            ui.add_space(disclosure_w(ui.style()));
            folder_glyph(ui);
            let label = super::flat_toggle(ui, false, egui::RichText::new(name).weak())
                .on_hover_text(missing_tip(&path.display().to_string()));
            if label.clicked() {
                // Checks again, in case the drive is back.
                out.actions.push(UiAction::OpenFolder(path.to_path_buf()));
            }
            root_menu(path, &label, out);
            return;
        }
        if app.has_subdirs(path) {
            if disclosure_chevron(ui, app.is_expanded(path)).clicked() {
                out.actions.push(UiAction::ToggleFolder(path.to_path_buf()));
            }
        } else {
            // Keeps a leaf's icon and name in line with its siblings'.
            ui.allocate_exact_size(
                egui::vec2(disclosure_w(ui.style()), ui.spacing().interact_size.y),
                egui::Sense::hover(),
            );
        }
        let icon = folder_glyph(ui);
        let label = super::flat_toggle(ui, selected, name);
        if icon.clicked() || label.clicked() {
            out.actions.push(UiAction::OpenFolder(path.to_path_buf()));
        }
        if depth == 0 {
            root_menu(path, &label, out);
        }
    });

    if app.focus() == Region::Folders && selected {
        ui.painter().rect_stroke(
            row.response.rect,
            2.0,
            egui::Stroke::new(2.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Inside,
        );
    }

    if app.is_expanded(path) {
        for child in app.subdirs(path) {
            folder_node(ui, app, child, depth + 1, out);
        }
    }
}

/// A root row's right-click menu.
fn root_menu(root: &Path, row: &egui::Response, out: &mut FrameOutput) {
    egui::Popup::context_menu(row).show(|ui| {
        if ui.button(crate::i18n::t().remove_folder).clicked() {
            out.actions.push(UiAction::RemoveFolder(root.to_path_buf()));
            ui.close();
        }
    });
}

/// What differs between a grid cell and a filmstrip cell.
pub(super) struct CellStyle {
    /// Corner radius, also used as the thumbnail inset.
    pub(super) corner: f32,
    /// The filmstrip's cells sit a shade darker than the grid's.
    strip: bool,
    rating: RatingMark,
    /// Draw a "…" placeholder while the thumbnail decodes (grid only).
    show_placeholder: bool,
}

/// How a cell shows its star rating.
enum RatingMark {
    /// A "★★★☆☆" label, shown even at 0, offset from the cell's bottom-left
    /// corner.
    Stars { dx: f32, dy: f32, size: f32 },
    /// One dot per star, sized with the cell and absent at 0. Star glyphs are
    /// illegible at filmstrip size.
    Dots,
}

pub(super) const GRID_CELL_STYLE: CellStyle = CellStyle {
    corner: 4.0,
    strip: false,
    rating: RatingMark::Stars {
        dx: 6.0,
        dy: -14.0,
        size: 13.0,
    },
    show_placeholder: true,
};

pub(super) const STRIP_CELL_STYLE: CellStyle = CellStyle {
    corner: 3.0,
    strip: true,
    rating: RatingMark::Dots,
    show_placeholder: false,
};

const PILL_CORNER: egui::Align2 = egui::Align2::RIGHT_TOP;

/// Radius of a corner badge, scaled with the UI text size.
fn badge_radius(style: &egui::Style) -> f32 {
    font_size::px(style, 9.0)
}

/// Centre of the corner badge `align` names in a cell of `rect`, inset past the
/// rounded corner.
fn badge_center(
    rect: egui::Rect,
    style: &CellStyle,
    badge_r: f32,
    align: egui::Align2,
) -> egui::Pos2 {
    align.pos_in_rect(&rect.shrink(style.corner + badge_r))
}

/// Thumbnail cell shared by the grid and the filmstrip, `size` points
/// across: square in the Grid, the photo's shape in the filmstrip. A cell in the
/// multi-selection gets an outline, and the active cell `sel` a thicker one.
/// A click on the stack badge pushes [`UiAction::ToggleStack`] to `actions`
/// and is not a click on the cell. Records where the cell and its badge
/// landed.
pub(super) fn thumbnail_cell(
    ui: &mut egui::Ui,
    app: &mut App,
    pos: usize,
    size: egui::Vec2,
    sel: Option<usize>,
    style: &CellStyle,
    actions: &mut Vec<UiAction>,
) -> egui::Response {
    let primary = sel == Some(pos);
    let selected = app.is_selected(pos);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    app.record_cell_rect(pos, rect);
    if let Some(name) = app.cell_label(pos) {
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, &name)
        });
    }

    let colors = theme::colors(ui.ctx());
    let marked = selected || primary;
    let bg = match (style.strip, marked) {
        (true, false) => colors.strip_cell,
        (true, true) => colors.strip_cell_selected,
        (false, false) => colors.grid_cell,
        (false, true) => colors.grid_cell_selected,
    };
    ui.painter().rect_filled(rect, style.corner, bg);

    let badge = app
        .stack_badge_at(pos)
        .map(|(_, n, expanded)| (n, expanded));
    let card_step = font_size::px(ui.style(), 3.0);
    let cards = badge.is_some_and(|(_, expanded)| !expanded) && !style.strip;
    let mut inner = rect.shrink(style.corner);
    if cards {
        inner.min.y += 2.0 * card_step;
        inner.max.x -= 2.0 * card_step;
    }
    let mut pill_anchor = inner;

    if let Some((tex, tw, th)) = app.thumb_texture_for(pos) {
        let scale = (inner.width() / tw as f32).min(inner.height() / th as f32);
        let dw = tw as f32 * scale;
        let dh = th as f32 * scale;
        let img_rect = egui::Rect::from_center_size(inner.center(), egui::vec2(dw, dh));
        if cards {
            for k in [2.0, 1.0] {
                let card = img_rect.translate(egui::vec2(k * card_step, -k * card_step));
                ui.painter().rect(
                    card,
                    style.corner,
                    colors.stack_card,
                    egui::Stroke::new(1.0_f32, bg),
                    egui::StrokeKind::Inside,
                );
            }
        }
        egui::Image::from_texture((tex, egui::vec2(dw, dh)))
            .tint(super::photo_tint(app.flag_at(pos)))
            .paint_at(ui, img_rect);
        pill_anchor = img_rect;
        #[cfg(target_arch = "wasm32")]
        if ui.is_rect_visible(img_rect) {
            crate::web::analytics::photo_drawn();
        }
    } else if style.show_placeholder {
        // A failed decode must not look like one still loading.
        let (text, size, color) = if app.thumb_failed_at(pos) {
            (crate::i18n::t().thumb_unreadable, 12.0, colors.danger)
        } else {
            ("\u{2026}", 18.0, colors.label)
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(font_size::px(ui.style(), size)),
            color,
        );
    }

    if let Some((n, expanded)) = badge {
        let pill = stack_pill(ui, pill_anchor, rect, n, expanded, &colors);
        app.record_badge_rect(pos, pill);
        let t = crate::i18n::t();
        let tip = if expanded {
            t.collapse_stack
        } else {
            t.expand_stack
        };
        if ui
            .interact(pill, response.id.with("stack"), egui::Sense::click())
            .on_hover_text(tip)
            .clicked()
        {
            actions.push(UiAction::ToggleStack(pos));
        }
    }

    // The top-left corner holds the flag, then the selection check, each only
    // when it applies.
    let badge_r = badge_radius(ui.style());
    let mut top_left = badge_center(rect, style, badge_r, egui::Align2::LEFT_TOP);
    let flag = app.flag_at(pos);
    if let Some(flag) = flag {
        let c = top_left;
        top_left.x += 2.4 * badge_r;
        ui.painter()
            .circle_filled(c, badge_r, egui::Color32::from_black_alpha(170));
        let mark = egui::Rect::from_center_size(c, egui::Vec2::splat(badge_r * 1.3));
        let color = super::flag_color(&colors, Some(flag), colors.value);
        super::paint_flag(ui.painter(), mark, Some(flag), color, true);
    }

    // The color label fills the cell's bottom margin, below the thumbnail.
    if let Some(label) = app.label_at(pos) {
        let strip = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - style.corner),
            rect.right_bottom(),
        );
        ui.painter().rect_filled(
            strip,
            egui::CornerRadius {
                sw: style.corner as u8,
                se: style.corner as u8,
                ..Default::default()
            },
            label_color(label),
        );
    }

    let stars = app.rating_at(pos);
    match style.rating {
        RatingMark::Stars { dx, dy, size } => {
            let font = egui::FontId::proportional(font_size::px(ui.style(), size));
            let start = egui::pos2(
                rect.left() + font_size::px(ui.style(), dx),
                rect.bottom() + font_size::px(ui.style(), dy),
            );
            // Only the stars a photo has; an unrated cell shows none.
            if stars > 0 {
                ui.painter().text(
                    start,
                    egui::Align2::LEFT_CENTER,
                    "\u{2605}".repeat(stars.min(5) as usize),
                    font,
                    colors.star,
                );
            }
            if let Some((score, stale)) = app.score_at(pos) {
                // A smaller number on a half-black disc in the right corner,
                // so it reads over any cell and stays put as the stars change.
                let text = if stale {
                    egui::Color32::WHITE.gamma_multiply(0.45)
                } else {
                    egui::Color32::WHITE
                };
                let galley = ui.painter().layout_no_wrap(
                    score.value.to_string(),
                    egui::FontId::proportional(font_size::px(ui.style(), size * 0.75)),
                    text,
                );
                let r = galley.size().max_elem() / 2.0 + font_size::px(ui.style(), 2.5);
                let center = egui::pos2(rect.right() - font_size::px(ui.style(), dx) - r, start.y);
                ui.painter()
                    .circle_filled(center, r, egui::Color32::from_black_alpha(128));
                ui.painter()
                    .galley(center - galley.size() / 2.0, galley, text);
                let shown = egui::Rect::from_center_size(center, egui::Vec2::splat(r * 2.0));
                ui.interact(shown, response.id.with("score"), egui::Sense::hover())
                    .on_hover_text(score_tip(score, stale));
            }
        }
        RatingMark::Dots => {
            let r = (size.y * 0.028).max(2.0);
            let step = r * 2.8;
            let first =
                rect.left_bottom() + egui::vec2(style.corner + r + 1.0, -(style.corner + r + 1.0));
            for i in 0..stars {
                ui.painter().circle(
                    first + egui::vec2(i as f32 * step, 0.0),
                    r,
                    colors.star,
                    egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(160)),
                );
            }
        }
    }

    if marked {
        let width = if primary { 1.5f32 } else { 1.0f32 };
        ui.painter().rect_stroke(
            rect,
            style.corner,
            egui::Stroke::new(width, colors.selection),
            egui::StrokeKind::Inside,
        );
        // Filmstrip cells are too small to carry a check as well.
        if !style.strip {
            let check_r = badge_r * 0.7;
            // Alone it hugs the corner like the badges' own inset.
            let c = if top_left == badge_center(rect, style, badge_r, egui::Align2::LEFT_TOP) {
                badge_center(rect, style, check_r, egui::Align2::LEFT_TOP)
            } else {
                top_left
            };
            selection_check(ui, c, check_r, colors.selection);
        }
    }

    response
}

/// Why a photo got its score: the base it started from, each defect with
/// the points it cost, and whether an edit has made it stale.
pub(super) fn score_tip(score: &crate::scoring::quality::QualityScore, stale: bool) -> String {
    let t = crate::i18n::t();
    let mut lines = vec![(t.quality_of)(score.value)];
    match score.base {
        Some(base) => {
            lines.push(match score.basis {
                crate::scoring::quality::Basis::TechnicalOnly => (t.base_technical)(base),
                crate::scoring::quality::Basis::WithAesthetics => (t.base_aesthetics)(base),
            });
            if score.deductions.is_empty() {
                lines.push(t.no_penalties.to_string());
            }
            lines.extend(
                score
                    .deductions
                    .iter()
                    .map(|d| format!("{} \u{2212}{}", (t.penalty)(d.penalty), d.points)),
            );
        }
        None => lines.push(t.score_no_breakdown.to_string()),
    }
    if stale {
        lines.push(t.score_stale.to_string());
    }
    lines.join("\n")
}

/// A stale score, one whose photo was edited after scoring, is dimmed.
pub(super) fn score_color(colors: &theme::Palette, stale: bool) -> egui::Color32 {
    if stale {
        colors.label.gamma_multiply(0.45)
    } else {
        colors.label
    }
}

/// The stack badge: a stack icon and the stack's full size `count` on a
/// pill, filled with the selection color while the stack is `expanded`.
/// Returns the pill's rect.
fn stack_pill(
    ui: &egui::Ui,
    anchor: egui::Rect,
    cell: egui::Rect,
    count: usize,
    expanded: bool,
    colors: &theme::Palette,
) -> egui::Rect {
    let (fill, ink) = if expanded {
        (colors.selection, egui::Color32::WHITE)
    } else {
        (colors.pill_fill, colors.pill_text)
    };
    let font = egui::FontId::proportional(font_size::px(ui.style(), 11.0));
    let galley = ui.painter().layout_no_wrap(count.to_string(), font, ink);
    let pad = egui::vec2(
        font_size::px(ui.style(), 5.0),
        font_size::px(ui.style(), 1.5),
    );
    let icon = egui::Vec2::splat(galley.size().y * 0.7);
    let gap = font_size::px(ui.style(), 3.0);
    let size = egui::vec2(icon.x + gap + galley.size().x, galley.size().y) + 2.0 * pad;
    let inset = font_size::px(ui.style(), 4.0);
    let pill = PILL_CORNER.align_size_within_rect(size, anchor.shrink(inset));
    let pill = pill.translate(egui::vec2(
        (cell.left() + inset - pill.left()).max(0.0),
        0.0,
    ));
    ui.painter().rect_filled(pill, size.y / 2.0, fill);
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(pill.left() + pad.x, pill.center().y - icon.y / 2.0),
        icon,
    );
    stack_icon(ui.painter(), icon_rect, ink);
    ui.painter().galley(
        egui::pos2(
            icon_rect.right() + gap,
            pill.center().y - galley.size().y / 2.0,
        ),
        galley,
        ink,
    );
    pill
}

/// Two offset cards, the back one outlined and the front one filled, drawn
/// as shapes so they need no glyph from the bundled fonts.
fn stack_icon(painter: &egui::Painter, rect: egui::Rect, ink: egui::Color32) {
    let card = egui::vec2(rect.width() * 0.75, rect.height() * 0.65);
    let corner = rect.height() * 0.12;
    let back = egui::Rect::from_min_size(egui::pos2(rect.right() - card.x, rect.top()), card);
    let front = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.bottom() - card.y), card);
    painter.rect_stroke(
        back,
        corner,
        egui::Stroke::new((rect.height() * 0.1).max(1.0), ink),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(front, corner, ink);
}

/// A blue disc with a white check, drawn as strokes so it needs no glyph from
/// the bundled fonts.
fn selection_check(ui: &egui::Ui, c: egui::Pos2, r: f32, fill: egui::Color32) {
    let painter = ui.painter();
    painter.circle(c, r, fill, egui::Stroke::new(1.0_f32, egui::Color32::WHITE));
    let stroke = egui::Stroke::new((r * 0.24).max(1.2), egui::Color32::WHITE);
    let a = c + egui::vec2(-0.45 * r, 0.02 * r);
    let b = c + egui::vec2(-0.12 * r, 0.35 * r);
    let d = c + egui::vec2(0.45 * r, -0.3 * r);
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, d], stroke);
}

/// What a click on cell `pos` does to the selection, by the modifiers held:
/// Shift selects a range, Cmd toggles the cell, and a plain click selects it
/// alone.
pub(super) fn click_action(ui: &egui::Ui, pos: usize) -> UiAction {
    let mods = ui.input(|i| i.modifiers);
    if mods.shift {
        UiAction::SelectRange(pos)
    } else if mods.command {
        UiAction::SelectToggle(pos)
    } else {
        UiAction::Select(pos)
    }
}

fn grid_cell(
    ui: &mut egui::Ui,
    app: &mut App,
    pos: usize,
    cell: f32,
    sel: Option<usize>,
    out: &mut FrameOutput,
) {
    let response = thumbnail_cell(
        ui,
        app,
        pos,
        egui::Vec2::splat(cell),
        sel,
        &GRID_CELL_STYLE,
        &mut out.actions,
    );
    // A search's photos come from many folders, and names repeat.
    let response = match app.cell_path(pos).filter(|_| app.on_results()) {
        Some(path) => response.on_hover_text(path.display().to_string()),
        None => response,
    };
    if response.clicked() {
        out.actions.push(click_action(ui, pos));
        out.actions.push(UiAction::Focus(Region::Grid));
    }
    if response.double_clicked() {
        out.actions.push(UiAction::OpenLoupe(pos));
    }
    super::photo_menu::on_cell(app, pos, Region::Grid, &response, out);
}
