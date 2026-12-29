//! The home page, shown when no folder is open. It draws the Grid's own
//! layout with nothing in it, so the window looks the way it will once a
//! folder opens and the tour can point at each region: the left panel lists
//! the folders added before with Add Folder over them, or Open Folder, the
//! toolbars and rail are switched off, and the content area is a field of
//! empty tiles, under the prompt and the Open Folder button while the
//! catalog has no folders.

use super::*;

/// Panels claim space in the order `ui::draw` claims them for the Grid, so
/// every region sits where it will once a folder is open.
pub(super) fn draw_home(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    left_panel(ui, app, out);
    draw_develop_rail(ui, app, false, out);
    #[cfg(not(target_arch = "wasm32"))]
    if app.search_on() && !app.folder_roots().is_empty() {
        search_bar(ui, app, out);
    }
    toolbar::placeholder_toolbar(ui, app);
    toolbar::placeholder_selection_bar(ui);
    content(ui, app, out);
    status_toast(ui, app);
    help_modal(ui, app, out);
    settings_modal(ui, app, out);
    #[cfg(target_arch = "wasm32")]
    modals::catalog_name_modal(ui, app, out);
}

/// The search field, where the Grid's title row has it: the catalog can be
/// searched with no folder open.
#[cfg(not(target_arch = "wasm32"))]
fn search_bar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    egui::Panel::top("folder_title").show_inside(ui, |ui| {
        ui.add_space(font_size::px(ui.style(), 4.0));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                search::field(ui, app, out);
                search::status(ui, app, out);
            });
        });
        ui.add_space(font_size::px(ui.style(), 4.0));
    });
}

/// The left panel's width, the Grid's minimum for its folder tree.
const PANEL_WIDTH: f32 = 220.0;
const PANEL_MARGIN: f32 = 12.0;

/// The folders added before, each a row that opens it, as the Grid's tree
/// lists them, with Add Folder over them; Open Folder before there are any.
fn left_panel(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let width = font_size::px(ui.style(), PANEL_WIDTH);
    let panel = egui::Panel::left("folders")
        .resizable(false)
        .exact_size(width)
        .show_inside(ui, |ui| {
            if app.folder_roots().is_empty() {
                let margin = font_size::px(ui.style(), PANEL_MARGIN);
                ui.add_space(margin);
            }
            grid::folder_list(ui, app, out);
        });
    tour::anchor(ui.ctx(), tour::TourStep::Folders, panel.response.rect);
}

const BUTTON_WIDTH: f32 = 220.0;
const BUTTON_HEIGHT: f32 = 52.0;

/// The home page's one call to action, filled in the brand blue so it reads
/// as the thing to press.
fn open_folder_button(ui: &mut egui::Ui, app: &App, size: egui::Vec2, out: &mut FrameOutput) {
    let colors = theme::colors(ui.ctx());
    let pending = app.folder_pick_pending();
    let label = if pending {
        t().opening
    } else {
        t().open_folder
    };
    let resp = ui.add_enabled(
        !pending,
        egui::Button::new(
            egui::RichText::new(label)
                .size(font_size::px(ui.style(), 20.0))
                .color(colors.primary_text)
                .strong(),
        )
        .fill(colors.primary_fill)
        .corner_radius(10.0)
        .min_size(size),
    );
    if resp.hovered() && !pending {
        // A fixed fill gives no hover feedback of its own.
        ui.painter().rect_stroke(
            resp.rect.expand(2.0),
            12.0,
            egui::Stroke::new(2.0_f32, colors.selection),
            egui::StrokeKind::Outside,
        );
    }
    if resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        out.actions.push(UiAction::PickFolder);
    }
}

/// Under Open Folder, for someone who has no photos at hand or would rather
/// not grant a permission yet.
#[cfg(target_arch = "wasm32")]
fn samples_button(ui: &mut egui::Ui, app: &App, width: f32, out: &mut FrameOutput) {
    ui.add_space(font_size::px(ui.style(), 12.0));
    let label = egui::RichText::new(t().try_samples).size(font_size::px(ui.style(), 16.0));
    let button = egui::Button::new(label)
        .corner_radius(10.0)
        .min_size(egui::vec2(width, font_size::px(ui.style(), 40.0)));
    if ui
        .add_enabled(!app.folder_pick_pending(), button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        out.actions.push(UiAction::OpenSamples);
    }
}

/// Under Open Folder, for someone whose photos are all in Apple Photos.
fn apple_photos_button(ui: &mut egui::Ui, app: &App, width: f32, out: &mut FrameOutput) {
    ui.add_space(font_size::px(ui.style(), 12.0));
    let label = egui::RichText::new(t().apple_photos).size(font_size::px(ui.style(), 16.0));
    let button = egui::Button::new(label)
        .corner_radius(10.0)
        .min_size(egui::vec2(width, font_size::px(ui.style(), 40.0)));
    if ui
        .add_enabled(!app.folder_pick_pending(), button)
        .on_hover_text(t().apple_photos_tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        out.actions.push(UiAction::OpenApplePhotos);
    }
}

const TILE: f32 = crate::app::GRID_CELL_PT;
/// How far the overlay darkens the placeholder layout behind the card, and
/// the card's widest.
const OVERLAY_ALPHA: u8 = 150;
const CARD_WIDTH: f32 = 820.0;
/// The room inside the card, sides and top-bottom.
const CARD_PAD: egui::Vec2 = egui::vec2(72.0, 64.0);
const TILE_GAP: f32 = 8.0;

/// Rows of empty tiles where the thumbnails will go. While the catalog has
/// no folders, the whole layout dimmed and a card over it holding the
/// prompt, the buttons, on the web a note on the browser's file permission,
/// and a Take the Tour link.
fn content(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let pal = theme::colors(ui.ctx());
    let tile_fill = pal.panel.lerp_to_gamma(pal.value, 0.05);
    let panel = egui::CentralPanel::default().show_inside(ui, |ui| {
        let area = ui.max_rect();
        let painter = ui.painter_at(area);
        let step = TILE + TILE_GAP;
        let cols = ((area.width() + TILE_GAP) / step).floor().max(1.0) as usize;
        let rows = ((area.height() + TILE_GAP) / step).ceil() as usize;
        for row in 0..rows {
            for col in 0..cols {
                let min = area.min + egui::vec2(col as f32 * step, row as f32 * step);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, egui::vec2(TILE, TILE)),
                    6.0,
                    tile_fill,
                );
            }
        }

        // A catalog with folders lists them on the left; picking one is the
        // way in, so the card has nothing to add.
        if !app.folder_roots().is_empty() {
            return;
        }

        // One dim layer over every placeholder region below the header, so
        // the layout reads as a preview behind the card. It paints on the
        // panels' own layer after them and before the card's widgets.
        let screen = ui.ctx().content_rect();
        let top =
            tour::anchored(ui.ctx(), tour::TourStep::Header).map_or(screen.min.y, |h| h.max.y);
        ui.ctx()
            .layer_painter(egui::LayerId::background())
            .rect_filled(
                egui::Rect::from_min_max(egui::pos2(screen.min.x, top), screen.max),
                0.0,
                egui::Color32::from_black_alpha(OVERLAY_ALPHA),
            );

        let prompt = egui::RichText::new(t().landing_prompt)
            .size(font_size::px(ui.style(), 32.0))
            .color(pal.value)
            .strong();
        let tagline = egui::RichText::new(t().landing_tagline)
            .size(font_size::px(ui.style(), 19.0))
            .color(pal.label);
        // The tiles pack to the left like the Grid's, so the card centres on
        // the block they fill, not on the panel.
        let tiles_w = cols as f32 * step - TILE_GAP;
        let width = (tiles_w - 32.0)
            .min(font_size::px(ui.style(), CARD_WIDTH))
            .max(120.0);
        // The card's height is known only once it is laid out, so it centres
        // on last frame's and discards the frame when that changes.
        let size_id = ui.id().with("home_card_size");
        let last: Option<egui::Vec2> = ui.ctx().data(|d| d.get_temp(size_id));
        let height = last.map_or(font_size::px(ui.style(), 420.0), |s| s.y);
        let center = egui::pos2(
            area.min.x + tiles_w.min(area.width()) / 2.0,
            area.center().y,
        );
        let card = ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_center_size(
                    center,
                    egui::vec2(width, height),
                ))
                .layout(egui::Layout::top_down(egui::Align::Center)),
            |ui| {
                egui::Frame::popup(ui.style())
                    .fill(pal.window)
                    .corner_radius(14.0)
                    .inner_margin(egui::Margin::symmetric(
                        font_size::px(ui.style(), CARD_PAD.x).min(127.0) as i8,
                        font_size::px(ui.style(), CARD_PAD.y).min(127.0) as i8,
                    ))
                    .show(ui, |ui| {
                        ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(prompt).wrap());
                            ui.add_space(font_size::px(ui.style(), 10.0));
                            ui.add(egui::Label::new(tagline).wrap());
                            ui.add_space(font_size::px(ui.style(), 40.0));
                            let size = egui::vec2(
                                font_size::px(ui.style(), BUTTON_WIDTH),
                                font_size::px(ui.style(), BUTTON_HEIGHT),
                            );
                            open_folder_button(ui, app, size, out);
                            #[cfg(target_arch = "wasm32")]
                            samples_button(ui, app, size.x, out);
                            if crate::app::apple_photos::AVAILABLE {
                                apple_photos_button(ui, app, size.x, out);
                            }
                            ui.add_space(font_size::px(ui.style(), 20.0));
                            allow_note(ui);
                            if ui.link(t().take_tour).on_hover_text(t().tour_tip).clicked() {
                                out.actions.push(UiAction::StartTour);
                            }
                        });
                    })
                    .response
                    .rect
                    .size()
            },
        );
        let size = card.inner;
        if last.is_none_or(|s| (s.y - size.y).abs() > 0.5) {
            ui.ctx().data_mut(|d| d.insert_temp(size_id, size));
            ui.ctx().request_discard("home card size");
        }
    });
    tour::anchor(ui.ctx(), tour::TourStep::Content, panel.response.rect);
}

/// Web only: picking a folder hands the browser a File System Access
/// permission, so the card says up front which button to press.
fn allow_note(ui: &mut egui::Ui) {
    let note = t().landing_allow_note;
    if note.is_empty() {
        return;
    }
    let note = egui::RichText::new(note).color(theme::colors(ui.ctx()).label);
    // Its lines start flush left, the block centred under the buttons.
    ui.add(egui::Label::new(note).halign(egui::Align::LEFT).wrap());
    ui.add_space(font_size::px(ui.style(), 20.0));
}
