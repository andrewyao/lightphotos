use super::grid::{click_action, thumbnail_cell, STRIP_CELL_STYLE};
use super::*;

use super::form::{self, Button, Role};
use crate::app::GRID_CELL_PT;
use crate::app::{
    compare_zoom_uv, App, CropEdge, CropOverlay, FocusLevel, PickHow, Region, StraightenTool,
    TileFidelity,
};
use crate::decode::image_decode;

pub(super) fn draw_loupe(ui: &mut egui::Ui, app: &mut App, out: &mut FrameOutput) {
    let sel = app.sel();

    // Added before the filmstrip so it sits along the window's bottom edge,
    // under the strip.
    if app.metadata_panel_visible() {
        draw_loupe_info_bar(ui, app, out);
    }

    if app.filmstrip_visible() {
        let strip_h = (GRID_CELL_PT * 0.55).clamp(72.0, 200.0) + 8.0;
        egui::Panel::bottom("filmstrip")
            .exact_size(strip_h)
            .show_inside(ui, |ui| {
                // Every cell is this tall and as wide as its photo's shape.
                let cell_h = strip_h - 16.0;
                let (layout, shift) =
                    app.strip_layout(cell_h, STRIP_CELL_STYLE.corner, ui.spacing().item_spacing.x);

                // egui's horizontal ScrollArea ignores a vertical mouse wheel,
                // so read the vertical delta here and step through photos.
                if ui.rect_contains_pointer(ui.max_rect()) {
                    let dy = ui.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        out.actions.push(UiAction::ScrollFilmstrip(dy));
                    }
                }

                // egui has no `show_columns`, so build only the cells in view by
                // hand and report the range so thumbnail loading follows scrolling.
                let mut area = egui::ScrollArea::horizontal().auto_shrink([false, false]);
                let scroll_x_id = egui::Id::new("filmstrip_scroll_x");
                let target_id = egui::Id::new("filmstrip_scroll_target");
                // A thumbnail that loads with a new shape resizes its cell. Scroll
                // with it so the cells on screen don't jump.
                if shift != 0.0 {
                    ui.ctx().data_mut(|d| {
                        if let Some(target) = d.get_temp::<f32>(target_id) {
                            d.insert_temp(target_id, target + shift);
                        }
                    });
                    let x = ui
                        .ctx()
                        .data(|d| d.get_temp::<f32>(scroll_x_id))
                        .unwrap_or(0.0);
                    area = area.scroll_offset(egui::vec2(x + shift, 0.0));
                }
                // The strip scrolls only when a new selection lands at the edge
                // of last frame's visible range. It then animates toward a
                // centered target and stops setting `scroll_offset` once there,
                // so it doesn't fight manual scrolling.
                if let Some(sel) = sel {
                    let last_sel_id = egui::Id::new("filmstrip_last_sel");
                    let anim_id = egui::Id::new("filmstrip_scroll_anim");

                    let prev_sel = ui.ctx().data(|d| d.get_temp::<usize>(last_sel_id));
                    let sel_changed = prev_sel != Some(sel);
                    ui.ctx().data_mut(|d| d.insert_temp(last_sel_id, sel));

                    if sel_changed {
                        let (first, last) = app.strip_range();
                        const EDGE_MARGIN: usize = 1;
                        let near_edge =
                            sel < first.saturating_add(EDGE_MARGIN) || sel + EDGE_MARGIN >= last;
                        if let (true, Some((left, size))) = (near_edge, layout.cell(sel)) {
                            let max_scroll = (layout.total_width() - ui.available_width()).max(0.0);
                            let target = (left + size.x * 0.5 - ui.available_width() * 0.5)
                                .clamp(0.0, max_scroll);
                            ui.ctx().data_mut(|d| d.insert_temp(target_id, target));
                        }
                    }

                    if let Some(target) = ui.ctx().data(|d| d.get_temp::<f32>(target_id)) {
                        let animated = ui.ctx().animate_value_with_time(anim_id, target, 0.15);
                        area = area.scroll_offset(egui::vec2(animated, 0.0));
                        if (animated - target).abs() > 0.5 {
                            app.request_redraw();
                        } else {
                            ui.ctx().data_mut(|d| d.remove::<f32>(target_id));
                        }
                    }
                }
                let shown = area.show_viewport(ui, |ui, viewport| {
                    let (first, last) = layout.range_in(viewport.min.x, viewport.max.x);
                    app.set_visible_strip_range(first, last);

                    ui.horizontal(|ui| {
                        // Spacers keep the full content width for the scrollbar.
                        let edge = |pos| layout.cell(pos).map_or(layout.total_width(), |c| c.0);
                        ui.add_space(edge(first));
                        for pos in first..last {
                            if let Some((_, size)) = layout.cell(pos) {
                                filmstrip_cell(ui, app, pos, size, sel, out);
                            }
                        }
                        ui.add_space(layout.total_width() - edge(last));
                    });
                });
                let x = shown.state.offset.x;
                ui.ctx().data_mut(|d| d.insert_temp(scroll_x_id, x));

                region_focus_marker(ui, app, Region::Filmstrip);
            });
    }

    // Not a CentralPanel. egui treats the root UI's unused rect as "not over
    // egui" (`is_pointer_over_egui`), so zoom, pan, and clicks there reach the
    // app. A CentralPanel would claim that input.
    let mut central = ui.available_rect_before_wrap();
    if app.compare_tiles().is_some() {
        if crate::app::compare_claims_pane() {
            egui::Panel::right("draw_compare_tiles")
                .exact_size(central.width() / 2.0)
                .show_inside(ui, |ui| {
                    compare_toolbar(ui, app, out);
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| draw_compare_tiles(ui, app, out));
                });
            central = ui.available_rect_before_wrap();
        } else {
            let whole = central;
            central =
                egui::Rect::from_min_max(whole.min, egui::pos2(whole.center().x, whole.max.y));
            let right =
                egui::Rect::from_min_max(egui::pos2(whole.center().x, whole.min.y), whole.max);
            ui.painter_at(right)
                .rect_filled(right, 0.0, theme::colors(ui.ctx()).panel);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(right));
            compare_toolbar(&mut child, app, out);
            draw_compare_tiles(&mut child, app, out);
        }
    }
    out.loupe_rect = Some(central);
    super::photo_menu::on_loupe(ui, app, central, out);

    // `region_focus_marker` uses `ui.min_rect()`, which doesn't cover this
    // unclaimed rect, so draw against `central` directly.
    if app.focus() == Region::Detail
        && app.focus_level() == FocusLevel::Selected
        && !app.fullscreen_shown()
    {
        ui.painter_at(central).rect_stroke(
            central.shrink(2.0),
            2.0,
            egui::Stroke::new(1.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Outside,
        );
    }

    app.set_compare_hover(false, false);
    if app.crop_rect().is_some() && app.straighten_tool() != StraightenTool::Off {
        loupe_straighten_overlay(ui, app, central, out);
    } else if app.crop_rect().is_some() {
        loupe_crop_overlay(ui, app, central, out);
    } else if app.touchup_active() {
        loupe_touchup_overlay(ui, app, central, out);
    } else if app.masks_shown() {
        super::mask_overlay::loupe_mask_overlay(ui, app, central, out);
    } else if app.wb_picker_active() {
        loupe_wb_picker_overlay(ui, app, central, out);
    } else if app.compare() {
        loupe_compare_overlay(ui, central);
    } else {
        compare_zoom_marker(ui, app, central);
    }

    if app.dragging {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}

fn loupe_touchup_overlay(ui: &mut egui::Ui, app: &App, central: egui::Rect, out: &mut FrameOutput) {
    let painter = ui.painter_at(central);
    let spots: &[crate::develop::TouchUp] = if app.touchup_spots_shown() {
        app.current_touchups()
    } else {
        &[]
    };
    for (i, t) in spots.iter().enumerate() {
        let c = app.loupe_source_to_screen(central, t.center[0], t.center[1]);
        let radius = touchup_screen_radius(app, central, t.center, t.radius).max(3.0);
        let selected = app.touchup_selected() == Some(i);
        painter.circle_stroke(
            c,
            radius,
            egui::Stroke::new(
                if selected { 2.5_f32 } else { 1.2_f32 },
                if selected {
                    theme::colors(ui.ctx()).cursor
                } else {
                    egui::Color32::from_white_alpha(190)
                },
            ),
        );
        painter.circle_filled(
            c,
            3.0,
            if selected {
                theme::colors(ui.ctx()).cursor
            } else {
                egui::Color32::WHITE
            },
        );
    }
    // The Generative brush takes the drag and the click while it is on.
    #[cfg(not(target_arch = "wasm32"))]
    let generative = app.generative_view();
    #[cfg(not(target_arch = "wasm32"))]
    let fill_pins = generative
        .as_ref()
        .map(|g| draw_fill_marks(ui, app, central, g))
        .unwrap_or_default();
    #[cfg(not(target_arch = "wasm32"))]
    let (paints, spots_click) = (
        generative.as_ref().is_some_and(|g| g.armed),
        !generative.as_ref().is_some_and(|g| g.on),
    );
    #[cfg(target_arch = "wasm32")]
    let (paints, spots_click) = (false, true);
    egui::Area::new(egui::Id::new("loupe_touchup"))
        .order(egui::Order::Foreground)
        .fixed_pos(central.min)
        .show(ui.ctx(), |ui| {
            let sense = if paints {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::click()
            };
            let (_id, resp) = ui.allocate_exact_size(central.size(), sense);
            #[cfg(not(target_arch = "wasm32"))]
            if paints {
                generative_brush(ui, app, central, &resp, &fill_pins, out);
            }
            if let Some(p) = resp.hover_pos() {
                // The brush itself is the cursor: a circle the size of the
                // spot a click would add.
                let painter = ui.painter_at(central);
                let radius = app.touchup_radius();
                brush_cursor(
                    ui,
                    &painter,
                    app,
                    central,
                    p,
                    radius,
                    app.touchup_feather(),
                    false,
                );

                // The wheel sizes the brush instead of zooming, and Shift+wheel
                // feathers it. Alt still pans through `App::on_scroll`.
                let (delta, shift, alt) =
                    ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift, i.modifiers.alt));
                if !alt && shift {
                    // macOS turns a Shift+wheel into horizontal scrolling.
                    let d = if delta.y != 0.0 { delta.y } else { delta.x };
                    if d != 0.0 {
                        out.actions.push(UiAction::SetTouchUpFeather(
                            app.touchup_feather() + d * 0.0025,
                        ));
                    }
                } else if !alt && delta.y != 0.0 {
                    out.actions.push(UiAction::SetTouchUpRadius(
                        app.touchup_radius() * (delta.y * 0.0025).exp(),
                    ));
                }
            }
            if resp.clicked() && spots_click {
                if let Some(p) = resp.interact_pointer_pos() {
                    let (u, v) = app.loupe_screen_to_source(central, p);
                    let mut hit = None;
                    for (i, t) in spots.iter().enumerate() {
                        let (radius_u, radius_v) = app.touchup_uv_radii(t.radius);
                        let dx = (u - t.center[0]) / radius_u;
                        let dy = (v - t.center[1]) / radius_v;
                        if dx * dx + dy * dy <= 1.0 {
                            hit = Some(i);
                            break;
                        }
                    }
                    if let Some(i) = hit {
                        out.actions.push(UiAction::SelectTouchUp(i));
                    } else if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                        out.actions.push(UiAction::TouchUpClick(u, v));
                    }
                }
            }
        });
}

/// How near a fill's pin, in points, a click picks it rather than painting.
#[cfg(not(target_arch = "wasm32"))]
const FILL_PIN_REACH: f32 = 10.0;

/// Draws a pin at the middle of each of the photo's fills, the picked one
/// lit, and a spinner where a generation is running. Returns the pins'
/// screen positions, in fill order.
#[cfg(not(target_arch = "wasm32"))]
fn draw_fill_marks(
    ui: &egui::Ui,
    app: &App,
    central: egui::Rect,
    g: &crate::app::GenerativeView,
) -> Vec<egui::Pos2> {
    let painter = ui.painter_at(central);
    let on_screen = |at: &[f32; 2]| app.loupe_source_to_screen(central, at[0], at[1]);
    let pins: Vec<egui::Pos2> = g.pins.iter().map(on_screen).collect();
    if app.touchup_spots_shown() {
        let colors = theme::colors(ui.ctx());
        for (i, &at) in pins.iter().enumerate() {
            let picked = g.picked.is_some_and(|p| p.index == i);
            // Dark under light, so the pin reads on bright and dark photos.
            painter.circle_filled(at, 6.5, egui::Color32::from_black_alpha(160));
            let fill = if picked {
                colors.cursor
            } else {
                egui::Color32::WHITE
            };
            painter.circle_filled(at, 5.0, fill);
        }
    }
    if let crate::app::JobView::Generating { at: Some(at), .. } = &g.job {
        let size = 28.0;
        let rect = egui::Rect::from_center_size(on_screen(at), egui::vec2(size, size));
        painter.circle_filled(
            rect.center(),
            size * 0.75,
            egui::Color32::from_black_alpha(140),
        );
        egui::Spinner::new()
            .size(size)
            .color(egui::Color32::WHITE)
            .paint_at(ui, rect);
    }
    pins
}

/// The Generative brush on the whole image: a press on a fill's pin picks
/// that fill; any other press starts a stroke, which gains each place the
/// pointer moves to and is sent when the button lets go.
#[cfg(not(target_arch = "wasm32"))]
fn generative_brush(
    ui: &egui::Ui,
    app: &App,
    central: egui::Rect,
    resp: &egui::Response,
    pins: &[egui::Pos2],
    out: &mut FrameOutput,
) {
    let ctx = ui.ctx();
    let uv = |p: egui::Pos2| {
        let (u, v) = app.loupe_screen_to_source(central, p);
        [u, v]
    };
    let mut push = |action: FillAction| out.actions.push(UiAction::Fill(action));
    let down = ui.input(|i| i.pointer.primary_down());
    let at = ctx.pointer_latest_pos();
    let pin_at = |p: egui::Pos2| {
        app.touchup_spots_shown()
            .then(|| {
                pins.iter()
                    .position(|pin| pin.distance(p) <= FILL_PIN_REACH)
            })
            .flatten()
    };
    let painting = app
        .generative_view()
        .is_some_and(|g| matches!(g.job, crate::app::JobView::Painting));
    if painting {
        match at {
            Some(p) if down => push(FillAction::Drag(uv(p))),
            _ if down => {}
            _ => push(FillAction::Release(
                at.filter(|p| central.contains(*p)).map(uv),
            )),
        }
    } else if down && resp.is_pointer_button_down_on() {
        let origin = ctx
            .input(|i| i.pointer.press_origin())
            .or_else(|| resp.interact_pointer_pos());
        if let Some(origin) = origin.filter(|o| pin_at(*o).is_none()) {
            push(FillAction::Press(uv(origin)));
            if let Some(p) = at.filter(|p| *p != origin) {
                push(FillAction::Drag(uv(p)));
            }
        }
    } else if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            match pin_at(p) {
                Some(i) => push(FillAction::Select(i)),
                // A press and release inside one frame: a single dab.
                None => {
                    push(FillAction::Press(uv(p)));
                    push(FillAction::Release(Some(uv(p))));
                }
            }
        }
    }
}

/// On-screen radius of a touch-up of `radius` centered at texture `center`,
/// averaged across the two axes since the stored radius is relative to the
/// image's shorter side.
/// A brush as the pointer: a ring the size of what a click paints, with an
/// inner ring where the feather ends and the brush is at full strength, and
/// a minus when it erases. Hides the system cursor. `radius` is in
/// shorter-side units.
#[allow(clippy::too_many_arguments)] // Each is one aspect of the drawn ring.
pub(super) fn brush_cursor(
    ui: &egui::Ui,
    painter: &egui::Painter,
    app: &App,
    central: egui::Rect,
    p: egui::Pos2,
    radius: f32,
    feather: f32,
    erase: bool,
) {
    ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    let (u, v) = app.loupe_screen_to_source(central, p);
    let r = touchup_screen_radius(app, central, [u, v], radius).max(3.0);
    // Dark under light, so the ring reads on bright and dark photos.
    let dark = egui::Stroke::new(2.5_f32, egui::Color32::from_black_alpha(160));
    let light = egui::Stroke::new(1.2_f32, egui::Color32::WHITE);
    painter.circle_stroke(p, r, dark);
    painter.circle_stroke(p, r, light);
    if feather < 1.0 {
        painter.circle_stroke(
            p,
            r * (1.0 - feather),
            egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(170)),
        );
    }
    if erase {
        let half = egui::vec2(4.0, 0.0);
        painter.line_segment([p - half, p + half], dark);
        painter.line_segment([p - half, p + half], light);
    } else {
        painter.circle_filled(p, 1.5, egui::Color32::WHITE);
    }
}

fn touchup_screen_radius(app: &App, central: egui::Rect, center: [f32; 2], radius: f32) -> f32 {
    let c = app.loupe_source_to_screen(central, center[0], center[1]);
    let (radius_u, radius_v) = app.touchup_uv_radii(radius);
    let edge_u = app.loupe_source_to_screen(central, center[0] + radius_u, center[1]);
    let edge_v = app.loupe_source_to_screen(central, center[0], center[1] + radius_v);
    ((edge_u - c).length() + (edge_v - c).length()) * 0.5
}

/// A transparent click-catcher over the image while the WB picker is armed.
/// The app disarms the picker after the click.
fn loupe_wb_picker_overlay(ui: &egui::Ui, app: &App, central: egui::Rect, out: &mut FrameOutput) {
    egui::Area::new(egui::Id::new("loupe_wb_picker"))
        .order(egui::Order::Foreground)
        .fixed_pos(central.min)
        .show(ui.ctx(), |ui| {
            let (_id, resp) = ui.allocate_exact_size(central.size(), egui::Sense::click());
            let painter = ui.painter_at(central);
            // A faint tint shows that picker mode is on.
            painter.rect_filled(central, 0.0, egui::Color32::from_white_alpha(10));
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if resp.clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let (u, v) = app.loupe_screen_to_source(central, p);
                    out.actions.push(UiAction::PickWhiteBalance(u, v));
                }
            }
        });
}

/// Divider and labels for before/after. The wgpu renderer draws the two halves.
fn loupe_compare_overlay(ui: &egui::Ui, central: egui::Rect) {
    let painter = ui.painter_at(central);
    let mid_x = central.center().x;
    painter.line_segment(
        [
            egui::pos2(mid_x, central.min.y),
            egui::pos2(mid_x, central.max.y),
        ],
        egui::Stroke::new(1.0f32, theme::colors(ui.ctx()).divider),
    );
    // Shadowed text so labels read over any image.
    let label = |p: egui::Pos2, align: egui::Align2, text: &str| {
        let font = egui::FontId::proportional(font_size::px(ui.style(), 13.0));
        painter.text(
            p + egui::vec2(1.0, 1.0),
            align,
            text,
            font.clone(),
            egui::Color32::BLACK,
        );
        painter.text(p, align, text, font, egui::Color32::WHITE);
    };
    let pad = 8.0;
    label(
        central.min + egui::vec2(pad, pad),
        egui::Align2::LEFT_TOP,
        t().before,
    );
    label(
        egui::pos2(central.max.x - pad, central.min.y + pad),
        egui::Align2::RIGHT_TOP,
        t().after,
    );
}

/// The info bar under the filmstrip: the selection's bar
/// (`toolbar::strip_bar`) centered, then a grouped photo's view icons. The
/// filename sits in the title bar above. Exposure sits under the Develop
/// panel's histogram.
fn draw_loupe_info_bar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let row_h = super::tabs::footer_height(ui);
    egui::Panel::bottom("loupe_info_bar")
        .exact_size(row_h)
        .show_inside(ui, |ui| {
            let rect = ui.max_rect();
            let pad = font_size::px(ui.style(), 14.0);
            let main_y = rect.center().y;
            zoom_control(ui, app, rect, pad, out);
            // Centered by last frame's width, so the first frame starts left.
            let width_id = egui::Id::new("loupe_bar_w");
            let last_w = ui.ctx().data(|d| d.get_temp::<f32>(width_id));
            let left = last_w.map_or(rect.left() + pad, |w| {
                (rect.center().x - w / 2.0).max(rect.left() + pad)
            });
            let row = egui::Rect::from_min_max(egui::pos2(left, rect.top()), rect.right_bottom());
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            let drawn = ui
                .scope_builder(egui::UiBuilder::new().max_rect(row).layout(layout), |ui| {
                    super::toolbar::toolbar_spacing(ui);
                    super::toolbar::strip_bar(ui, app, out);
                })
                .response
                .rect
                .width();
            if last_w.is_none_or(|w| (w - drawn).abs() > 0.5) {
                ui.ctx().data_mut(|d| d.insert_temp(width_id, drawn));
                ui.ctx().request_repaint();
            }

            // Subject selection is a way of viewing the photo, not an edit, so
            // it lives here rather than in the Develop panel.
            if crate::app::SHOW_SELECTION_BUTTONS && App::selection_supported() {
                let sel_size = egui::vec2(190.0, 22.0) * font_size::px(ui.style(), 1.0);
                let sel_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.right() - pad - sel_size.x, main_y - sel_size.y / 2.0),
                    sel_size,
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(sel_rect), |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let inverted = app.selection_inverted();
                            if ui
                                .add_enabled(
                                    app.selection_on(),
                                    egui::Button::selectable(inverted, t().invert),
                                )
                                .on_hover_text(t().invert_tip)
                                .clicked()
                            {
                                out.actions.push(UiAction::ToggleSelectionInvert);
                            }

                            // The label shows pending and "no subject" states, which
                            // would otherwise look like a broken button.
                            let label = if !app.selection_on() {
                                t().show_selection
                            } else if app.selection_pending() {
                                t().selection_pending
                            } else if app.current_selection().is_some() {
                                t().show_selection
                            } else {
                                t().no_subject
                            };
                            if ui
                                .add(egui::Button::selectable(app.selection_on(), label))
                                .on_hover_text(t().show_selection_tip)
                                .clicked()
                            {
                                out.actions.push(UiAction::ToggleSelection);
                            }
                        });
                    });
                });
            }
        });
}

/// The zoom slider and its readout at the info bar's right edge. The slider
/// runs from the fit to the closest zoom on a log scale, so each stretch of
/// it doubles the zoom about equally.
fn zoom_control(ui: &mut egui::Ui, app: &App, bar: egui::Rect, pad: f32, out: &mut FrameOutput) {
    let mut right = bar.right() - pad;
    if crate::app::SHOW_SELECTION_BUTTONS && App::selection_supported() {
        // The subject-selection buttons hold the corner.
        right -= font_size::px(ui.style(), 190.0) + pad;
    }
    let w = font_size::px(ui.style(), 180.0);
    let area = egui::Rect::from_min_max(
        egui::pos2(right - w, bar.top()),
        egui::pos2(right, bar.bottom()),
    );
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(layout), |ui| {
        let (lo, hi) = app.zoom_bounds();
        zoom_presets(ui, app, (lo, hi), out);
        let mut pct = app.zoom_percent();
        ui.spacing_mut().slider_width = ui.available_width();
        let slider = egui::Slider::new(&mut pct, lo * 100.0..=hi * 100.0)
            .logarithmic(true)
            .show_value(false)
            .handle_shape(egui::style::HandleShape::Circle);
        let resp = ui.add_enabled(hi > lo, slider).on_hover_text(t().zoom_tip);
        if resp.changed() {
            out.actions.push(UiAction::SetZoom(pct / 100.0));
        }
    });
}

/// The zoom readout, as a button whose menu jumps to Fit or a preset
/// percentage. The presets outside the zoom's range are left out.
fn zoom_presets(ui: &mut egui::Ui, app: &App, (lo, hi): (f32, f32), out: &mut FrameOutput) {
    let w = font_size::px(ui.style(), 64.0);
    // The bar sits at the window's bottom, so the menu opens upward.
    let text = format!("{} \u{23f6}", zoom_text(app));
    let button = ui.add_sized([w, ui.spacing().interact_size.y], egui::Button::new(text));
    egui::Popup::menu(&button)
        .align(egui::RectAlign::TOP_END)
        .show(|ui| zoom_items(ui, app, (lo, hi), out));
}

/// Fit and the preset percentages inside the zoom's range, the current one
/// marked.
pub(super) fn zoom_items(
    ui: &mut egui::Ui,
    app: &App,
    (lo, hi): (f32, f32),
    out: &mut FrameOutput,
) {
    const PRESETS: [f32; 6] = [0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
    let fit = app.fitted;
    if ui.selectable_label(fit, t().zoom_fit).clicked() && !fit {
        out.actions.push(UiAction::SetZoom(lo));
    }
    let cur = app.zoom_percent() / 100.0;
    for z in PRESETS.into_iter().filter(|&z| z > lo * 1.001 && z <= hi) {
        let on = !fit && (cur - z).abs() < z * 0.005;
        let label = if z == 1.0 {
            t().zoom_actual.to_string()
        } else {
            format!("{:.0}%", z * 100.0)
        };
        if ui.selectable_label(on, label).clicked() && !on {
            out.actions.push(UiAction::SetZoom(z));
        }
    }
}

/// "Fit" while the photo fits the window, else its zoom as a percentage of
/// its own pixels.
fn zoom_text(app: &App) -> String {
    if app.fitted {
        t().zoom_fit.to_string()
    } else {
        format!("{:.0}%", app.zoom_percent())
    }
}

/// The exposure readout under the histogram, Lightroom's order:
/// `ISO 200`, `55 mm`, `f/2.8`, `1/125 s`. Missing fields are omitted.
pub(super) fn exposure_parts(meta: &image_decode::ImageMetadata) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(iso) = meta.iso {
        parts.push(format!("ISO {iso}"));
    }
    if let Some(fl) = meta.focal_length {
        parts.push(format!("{} mm", fl.round() as i64));
    }
    if let Some(f) = meta.f_number {
        parts.push(format!("f/{f:.1}"));
    }
    if let Some(t) = meta.exposure_time {
        let shutter = format_shutter(t);
        if let Some(value) = shutter.strip_suffix('s') {
            parts.push(format!("{value} s"));
        }
    }
    parts
}

/// A fraction below one second (`1/250s`), otherwise whole or one-decimal
/// seconds.
pub(super) fn format_shutter(seconds: f64) -> String {
    if seconds <= 0.0 {
        return String::new();
    }
    if seconds < 1.0 {
        format!("1/{:.0}s", (1.0 / seconds).round())
    } else if (seconds - seconds.round()).abs() < 0.05 {
        format!("{seconds:.0}s")
    } else {
        format!("{seconds:.1}s")
    }
}

/// Decimal units, as Finder shows them: `3.7 MB`.
pub(super) fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `4032 × 3024 (12.2 MP)`.
pub(super) fn format_dimensions(w: u32, h: u32) -> String {
    let mp = w as f64 * h as f64 / 1_000_000.0;
    format!("{w} \u{d7} {h} ({mp:.1} MP)")
}

pub(super) fn format_aperture(f_number: f64) -> String {
    format!("f/{f_number:.1}")
}

/// Whole millimeters stay whole (`50 mm`), phone lenses keep a decimal
/// (`4.2 mm`).
pub(super) fn format_focal_length(mm: f64) -> String {
    if (mm - mm.round()).abs() < 0.05 {
        format!("{mm:.0} mm")
    } else {
        format!("{mm:.1} mm")
    }
}

/// `+1.3 EV`, `-0.7 EV`, and a plain `0 EV` with no sign.
pub(super) fn format_exposure_bias(ev: f64) -> String {
    if ev.abs() < 0.05 {
        "0 EV".to_string()
    } else {
        format!("{ev:+.1} EV")
    }
}

/// Five decimals is about a meter, finer than phone GPS.
pub(super) fn format_latitude(lat: f64) -> String {
    format!(
        "{:.5}\u{b0} {}",
        lat.abs(),
        if lat < 0.0 { 'S' } else { 'N' }
    )
}

pub(super) fn format_longitude(lon: f64) -> String {
    format!(
        "{:.5}\u{b0} {}",
        lon.abs(),
        if lon < 0.0 { 'W' } else { 'E' }
    )
}

pub(super) fn format_altitude(m: f64) -> String {
    format!("{m:.0} m")
}

pub(super) fn maps_url(gps: &image_decode::Gps) -> String {
    format!(
        "https://www.google.com/maps/search/?api=1&query={:.6},{:.6}",
        gps.lat, gps.lon
    )
}

/// The crop overlay and its drag handling. The crop rect is in texture space.
/// `App::loupe_tex_to_screen` maps it to screen, accounting for zoom, pan, and
/// rotation.
fn loupe_crop_overlay(ui: &egui::Ui, app: &App, central: egui::Rect, out: &mut FrameOutput) {
    let Some(rect) = app.crop_rect() else { return };

    let corner = |u, v| app.loupe_tex_to_screen(central, u, v);
    let tl = corner(rect.left, rect.top);
    let tr = corner(rect.right, rect.top);
    let bl = corner(rect.left, rect.bottom);
    let br = corner(rect.right, rect.bottom);
    let edges = [
        (CropEdge::Left, tl, bl),
        (CropEdge::Right, tr, br),
        (CropEdge::Top, tl, tr),
        (CropEdge::Bottom, bl, br),
    ];
    // `from_points` handles rotation swapping which corner is top-left.
    let crop_screen = egui::Rect::from_points(&[tl, tr, bl, br]).intersect(central);

    egui::Area::new(egui::Id::new("loupe_crop"))
        .order(egui::Order::Foreground)
        .fixed_pos(central.min)
        .show(ui.ctx(), |ui| {
            let (_id, resp) = ui.allocate_exact_size(central.size(), egui::Sense::drag());
            let painter = ui.painter_at(central);

            let dim = egui::Color32::from_black_alpha(150);
            let r = crop_screen;
            let full = central;
            let bands = [
                egui::Rect::from_min_max(full.min, egui::pos2(full.max.x, r.min.y)), // top
                egui::Rect::from_min_max(egui::pos2(full.min.x, r.max.y), full.max), // bottom
                egui::Rect::from_min_max(
                    egui::pos2(full.min.x, r.min.y),
                    egui::pos2(r.min.x, r.max.y),
                ), // left
                egui::Rect::from_min_max(
                    egui::pos2(r.max.x, r.min.y),
                    egui::pos2(full.max.x, r.max.y),
                ), // right
            ];
            for b in bands {
                if b.is_positive() {
                    painter.rect_filled(b, 0.0, dim);
                }
            }

            // Outline and the chosen composition guides.
            let line = egui::Color32::from_gray(235);
            painter.rect_stroke(
                r,
                0.0,
                egui::Stroke::new(1.5f32, line),
                egui::StrokeKind::Inside,
            );
            let faint = egui::Stroke::new(1.0f32, egui::Color32::from_white_alpha(70));
            for guide in crop_guides(app.crop_overlay(), r) {
                painter.add(egui::Shape::line(guide, faint));
            }
            // A handle dot at each edge midpoint.
            for (_, a, b) in edges {
                let mid = egui::pos2((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
                painter.circle_filled(mid, 5.0, line);
            }

            // An edge within the grab distance wins; otherwise a point inside
            // the rect moves the whole crop.
            const EDGE_GRAB_PX: f32 = 24.0;
            let inside_rect = |p: egui::Pos2| {
                let (u, v) = app.loupe_screen_to_tex(central, p);
                u >= rect.left && u <= rect.right && v >= rect.top && v <= rect.bottom
            };

            if let Some(p) = resp.hover_pos() {
                let icon = if let Some(edge) = nearest_edge(&edges, p, EDGE_GRAB_PX) {
                    match edge {
                        CropEdge::Left | CropEdge::Right => egui::CursorIcon::ResizeHorizontal,
                        CropEdge::Top | CropEdge::Bottom => egui::CursorIcon::ResizeVertical,
                    }
                } else if inside_rect(p) {
                    egui::CursorIcon::Move
                } else {
                    egui::CursorIcon::Default
                };
                ui.ctx().set_cursor_icon(icon);
            }

            if resp.drag_started() {
                if let Some(p) = resp.interact_pointer_pos() {
                    if let Some(edge) = nearest_edge(&edges, p, EDGE_GRAB_PX) {
                        out.actions.push(UiAction::CropGrab(edge));
                    } else if inside_rect(p) {
                        let (u, v) = app.loupe_screen_to_tex(central, p);
                        out.actions.push(UiAction::CropGrabMove(u, v));
                    }
                }
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let (u, v) = app.loupe_screen_to_tex(central, p);
                    out.actions.push(UiAction::CropDragTo(u, v));
                }
            }
            if resp.drag_stopped() {
                out.actions.push(UiAction::CropRelease);
            }
        });
}

/// The composition guides for `overlay` inside the crop box `r`, each a
/// polyline in screen points.
fn crop_guides(overlay: CropOverlay, r: egui::Rect) -> Vec<Vec<egui::Pos2>> {
    let at = |u: f32, v: f32| egui::pos2(r.min.x + u * r.width(), r.min.y + v * r.height());
    let verticals_and_horizontals = |fractions: &[f32], rows: &[f32]| {
        let mut lines = Vec::new();
        for &u in fractions {
            lines.push(vec![at(u, 0.0), at(u, 1.0)]);
        }
        for &v in rows {
            lines.push(vec![at(0.0, v), at(1.0, v)]);
        }
        lines
    };
    match overlay {
        CropOverlay::None => Vec::new(),
        CropOverlay::Thirds => {
            verticals_and_horizontals(&[1.0 / 3.0, 2.0 / 3.0], &[1.0 / 3.0, 2.0 / 3.0])
        }
        CropOverlay::Golden => {
            let (a, b) = (0.381_966, 0.618_034);
            verticals_and_horizontals(&[a, b], &[a, b])
        }
        // Square cells, eight across the shorter side.
        CropOverlay::Grid => {
            let cell = r.width().min(r.height()) / 8.0;
            if cell <= 0.0 {
                return Vec::new();
            }
            let steps = |len: f32| -> Vec<f32> {
                (1..)
                    .map(|i| i as f32 * cell / len)
                    .take_while(|&f| f < 1.0 - 1e-4)
                    .collect()
            };
            verticals_and_horizontals(&steps(r.width()), &steps(r.height()))
        }
        // A 45-degree line in from each corner, as long as the short side.
        CropOverlay::Diagonal => {
            let s = r.width().min(r.height());
            [
                (r.left_top(), egui::vec2(1.0, 1.0)),
                (r.right_top(), egui::vec2(-1.0, 1.0)),
                (r.left_bottom(), egui::vec2(1.0, -1.0)),
                (r.right_bottom(), egui::vec2(-1.0, -1.0)),
            ]
            .into_iter()
            .map(|(corner, dir)| vec![corner, corner + dir * s])
            .collect()
        }
        CropOverlay::Spiral => golden_spiral(r),
    }
}

/// A golden spiral stretched to fill `r`: the golden rectangle's squares cut
/// off left, top, right, bottom in turn, each with its divider and a quarter
/// arc that carries the spiral on into the next. A portrait box gets the
/// landscape spiral mirrored across its diagonal.
fn golden_spiral(r: egui::Rect) -> Vec<Vec<egui::Pos2>> {
    const PHI: f32 = 1.618_034;
    const ARC_STEPS: usize = 16;
    let portrait = r.height() > r.width();
    // Work in a PHI x 1 golden rectangle, then map onto `r`.
    let to_screen = |x: f32, y: f32| {
        let (u, v) = (x / PHI, y);
        let (u, v) = if portrait { (v, u) } else { (u, v) };
        egui::pos2(r.min.x + u * r.width(), r.min.y + v * r.height())
    };
    let (mut x0, mut y0, mut x1, mut y1) = (0.0f32, 0.0f32, PHI, 1.0f32);
    let mut lines = Vec::new();
    let mut spiral = Vec::new();
    let arc = |cx: f32, cy: f32, s: f32, from: f32, spiral: &mut Vec<egui::Pos2>| {
        for i in 0..=ARC_STEPS {
            let a = (from + i as f32 / ARC_STEPS as f32 * 0.5) * std::f32::consts::PI;
            spiral.push(to_screen(cx + s * a.cos(), cy + s * a.sin()));
        }
    };
    for step in 0..10 {
        match step % 4 {
            0 => {
                let s = y1 - y0;
                arc(x0 + s, y1, s, 1.0, &mut spiral);
                x0 += s;
                lines.push(vec![to_screen(x0, y0), to_screen(x0, y1)]);
            }
            1 => {
                let s = x1 - x0;
                arc(x0, y0 + s, s, 1.5, &mut spiral);
                y0 += s;
                lines.push(vec![to_screen(x0, y0), to_screen(x1, y0)]);
            }
            2 => {
                let s = y1 - y0;
                arc(x1 - s, y0, s, 0.0, &mut spiral);
                x1 -= s;
                lines.push(vec![to_screen(x1, y0), to_screen(x1, y1)]);
            }
            _ => {
                let s = x1 - x0;
                arc(x1, y1 - s, s, 0.5, &mut spiral);
                y1 -= s;
                lines.push(vec![to_screen(x0, y1), to_screen(x1, y1)]);
            }
        }
    }
    lines.push(spiral);
    lines
}

/// The Straighten tool: a drag draws a line, and the box Enter would crop to
/// shows slanted by the turn the line asks for. Before a line, the current
/// crop shows in its place.
fn loupe_straighten_overlay(ui: &egui::Ui, app: &App, central: egui::Rect, out: &mut FrameOutput) {
    let Some(rect) = app.crop_rect() else { return };
    let corners = app.straighten_outline().unwrap_or([
        (rect.left, rect.top),
        (rect.right, rect.top),
        (rect.right, rect.bottom),
        (rect.left, rect.bottom),
    ]);
    let quad = corners.map(|(u, v)| app.loupe_tex_to_screen(central, u, v));

    egui::Area::new(egui::Id::new("loupe_straighten"))
        .order(egui::Order::Foreground)
        .fixed_pos(central.min)
        .show(ui.ctx(), |ui| {
            let (_id, resp) = ui.allocate_exact_size(central.size(), egui::Sense::drag());
            let painter = ui.painter_at(central);
            dim_outside(
                &painter,
                central,
                quad,
                egui::Color32::from_black_alpha(150),
            );

            let line = egui::Color32::from_gray(235);
            let edge = egui::Stroke::new(1.5f32, line);
            for i in 0..4 {
                painter.line_segment([quad[i], quad[(i + 1) % 4]], edge);
            }
            let faint = egui::Stroke::new(1.0f32, egui::Color32::from_white_alpha(70));
            for i in 1..3 {
                let f = i as f32 / 3.0;
                painter.line_segment([quad[0].lerp(quad[1], f), quad[3].lerp(quad[2], f)], faint);
                painter.line_segment([quad[0].lerp(quad[3], f), quad[1].lerp(quad[2], f)], faint);
            }

            if let StraightenTool::Line { from, to } = app.straighten_tool() {
                let a = app.loupe_tex_to_screen(central, from.0, from.1);
                let b = app.loupe_tex_to_screen(central, to.0, to.1);
                let shadow = egui::Stroke::new(3.5f32, egui::Color32::from_black_alpha(160));
                painter.line_segment([a, b], shadow);
                painter.line_segment([a, b], egui::Stroke::new(1.5f32, line));
                for p in [a, b] {
                    painter.circle_filled(p, 4.0, line);
                }
            }

            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            let to_tex = |p| app.loupe_screen_to_tex(central, p);
            if resp.drag_started() {
                // The line starts where the press did, not where the drag
                // threshold was crossed.
                if let Some((u, v)) = ui.input(|i| i.pointer.press_origin()).map(to_tex) {
                    out.actions.push(UiAction::StraightenLineFrom(u, v));
                }
            }
            if resp.dragged() {
                if let Some((u, v)) = resp.interact_pointer_pos().map(to_tex) {
                    out.actions.push(UiAction::StraightenLineTo(u, v));
                }
            }
        });
}

/// Shade `outer` outside the convex `inner` quad, as four bands that each
/// join one side of `outer` to the matching side of `inner`.
fn dim_outside(
    painter: &egui::Painter,
    outer: egui::Rect,
    inner: [egui::Pos2; 4],
    color: egui::Color32,
) {
    let center = inner.iter().fold(egui::Vec2::ZERO, |s, p| s + p.to_vec2()) / 4.0;
    let center = center.to_pos2();
    let by_angle = |mut ps: [egui::Pos2; 4]| {
        ps.sort_by(|a, b| {
            let (a, b) = (*a - center, *b - center);
            a.y.atan2(a.x).total_cmp(&b.y.atan2(b.x))
        });
        ps
    };
    let inner = by_angle(inner);
    let outer = by_angle([
        outer.left_top(),
        outer.right_top(),
        outer.right_bottom(),
        outer.left_bottom(),
    ]);
    // Pair each inner corner with the outer corner it faces.
    let cost = |k: usize| -> f32 { (0..4).map(|i| inner[i].distance(outer[(i + k) % 4])).sum() };
    let k = (0..4)
        .min_by(|&a, &b| cost(a).total_cmp(&cost(b)))
        .unwrap_or(0);
    let mut mesh = egui::Mesh::default();
    for i in 0..4 {
        let base = mesh.vertices.len() as u32;
        for p in [
            outer[(i + k) % 4],
            outer[(i + k + 1) % 4],
            inner[(i + 1) % 4],
            inner[i],
        ] {
            mesh.colored_vertex(p, color);
        }
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(mesh);
}

/// The edge nearest to `p`, if within `threshold` px.
fn nearest_edge(
    edges: &[(CropEdge, egui::Pos2, egui::Pos2)],
    p: egui::Pos2,
    threshold: f32,
) -> Option<CropEdge> {
    let mut best: Option<(CropEdge, f32)> = None;
    for &(edge, a, b) in edges {
        let d = dist_to_segment(p, a, b);
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((edge, d));
        }
    }
    best.filter(|&(_, d)| d <= threshold).map(|(e, _)| e)
}

fn dist_to_segment(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 <= f32::EPSILON {
        return (p - a).length();
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    let proj = a + ab * t;
    (p - proj).length()
}

fn filmstrip_cell(
    ui: &mut egui::Ui,
    app: &mut App,
    pos: usize,
    size: egui::Vec2,
    sel: Option<usize>,
    out: &mut FrameOutput,
) {
    let response = thumbnail_cell(ui, app, pos, size, sel, &STRIP_CELL_STYLE, &mut out.actions);
    if response.clicked() {
        out.actions.push(click_action(ui, pos));
        out.actions.push(UiAction::Focus(Region::Filmstrip));
    }
    super::photo_menu::on_cell(app, pos, Region::Filmstrip, &response, out);
}

/// The Compare pane's toolbar along its bottom: how to load the tiles on
/// native, the page arrows for a group of more than one page, the picks'
/// rating and actions, and Set as representative while exactly one member
/// is picked, on one line.
fn compare_toolbar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let Some(tiles) = app.compare_tiles() else {
        return;
    };
    let t = crate::i18n::t();
    egui::Panel::bottom("compare_toolbar")
        .resizable(false)
        .show_inside(ui, |ui| {
            // One line that never wraps; a pane too narrow for it scrolls
            // sideways, as the selection bar does.
            egui::ScrollArea::horizontal()
                .id_salt("compare_toolbar_scroll")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(ui.spacing().interact_size.y);
                        super::toolbar::toolbar_spacing(ui);
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            ui.label(t.tile_load);
                            let current = app.tile_fidelity();
                            let name = |f| match f {
                                TileFidelity::Speed => t.tile_speed,
                                TileFidelity::Full => t.tile_full,
                            };
                            egui::ComboBox::from_id_salt("tile_fidelity")
                                .selected_text(name(current))
                                .width(0.0)
                                .show_ui(ui, |ui| {
                                    for f in [TileFidelity::Speed, TileFidelity::Full] {
                                        if ui.selectable_label(current == f, name(f)).clicked()
                                            && current != f
                                        {
                                            out.actions.push(UiAction::SetTileFidelity(f));
                                        }
                                    }
                                });
                            ui.separator();
                        }
                        super::toolbar::flag_filter_menu(
                            ui,
                            "compare_flag_filter",
                            &crate::navigation::FlagFilter::COMPARE,
                            app.compare_flag_filter(),
                            |f| out.actions.push(UiAction::SetCompareFlagFilter(f)),
                        );
                        if tiles.pages() > 1 {
                            ui.separator();
                            let first = tiles.page * crate::app::COMPARE_PAGE + 1;
                            let last = first + tiles.page_paths().len() - 1;
                            if ui
                                .add_enabled(tiles.page > 0, egui::Button::new("\u{2039}"))
                                .clicked()
                            {
                                out.actions.push(UiAction::ComparePage(tiles.page - 1));
                            }
                            ui.label((t.group_page)(first, last, tiles.group_len()));
                            if ui
                                .add_enabled(
                                    tiles.page + 1 < tiles.pages(),
                                    egui::Button::new("\u{203a}"),
                                )
                                .clicked()
                            {
                                out.actions.push(UiAction::ComparePage(tiles.page + 1));
                            }
                        }
                        if !app.group_picks().is_empty() {
                            ui.separator();
                        }
                        super::toolbar::pick_actions(ui, app, out);
                    });
                });
        });
}

/// One tile per member on the group's current page, each sampling
/// the zoom square. The representative is outlined in the selection color
/// and the picked members in the cursor color. A click picks only that
/// tile, Cmd-click toggles it, and Shift-click picks the run from the last
/// click across pages; the pane's toolbar (`compare_toolbar`) acts on the
/// picks and pages through a group of more than `COMPARE_PAGE` members. Each
/// tile carries its member's stars and score (`tile_marks`). The grid keeps one size across pages, so a short last page leaves
/// cells empty.
fn draw_compare_tiles(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let colors = theme::colors(ui.ctx());
    let Some(tiles) = app.compare_tiles() else {
        return;
    };
    let square = app.compare_square();
    let full = app.tile_fidelity() == TileFidelity::Full;
    let picks = app.group_picks();
    let compare_rep = app.compare_rep();
    let fit = tiles.group_len().clamp(1, crate::app::COMPARE_PAGE);
    let cols = (fit as f32).sqrt().ceil().max(1.0) as usize;
    let rows = fit.div_ceil(cols);
    let pad = 8.0;
    let avail = ui.available_size();
    let tile = ((avail.x - pad * (cols as f32 - 1.0)) / cols as f32)
        .min((avail.y - pad * (rows as f32 - 1.0)) / rows as f32)
        .max(16.0);
    ui.spacing_mut().item_spacing = egui::vec2(pad, pad);
    for row in tiles.members.chunks(cols) {
        ui.horizontal(|ui| {
            for m in row {
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(tile, tile), egui::Sense::click_and_drag());
                let Some(m) = m else {
                    ui.painter().rect_filled(rect, 0.0, colors.divider);
                    continue;
                };
                let (id, uv) = m.texture(square);
                let tint = super::photo_tint(app.member_flag(&m.path));
                ui.painter().image(id, rect, uv, tint);
                if full && m.full_loading(square) {
                    let side = font_size::px(ui.style(), 16.0);
                    let at = egui::Rect::from_min_size(
                        rect.right_top() + egui::vec2(-side - pad / 2.0, pad / 2.0),
                        egui::vec2(side, side),
                    );
                    ui.painter().circle_filled(
                        at.center(),
                        side * 0.7,
                        egui::Color32::from_black_alpha(140),
                    );
                    egui::Spinner::new()
                        .size(side)
                        .color(egui::Color32::WHITE)
                        .paint_at(ui, at);
                }
                let is_rep = compare_rep.as_ref() == Some(&m.path);
                let hovered = !resp.dragged() && ui.rect_contains_pointer(rect);
                tile_marks(ui, app, rect, &m.path, is_rep, hovered, out);
                let picked = picks.contains(&m.path.as_path());
                if resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    drag_tile_square(app, tile, resp.drag_delta(), out);
                } else if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    let mods = ui.input(|i| i.modifiers);
                    let how = if mods.shift {
                        PickHow::Range
                    } else if mods.command {
                        PickHow::Toggle
                    } else {
                        PickHow::Only
                    };
                    out.actions.push(UiAction::PickGroupTile {
                        path: m.path.clone(),
                        how,
                    });
                }
                // One width for every tile, so only the color tells the
                // representative and the picks from the rest.
                let color = if is_rep {
                    colors.selection
                } else if picked {
                    colors.cursor
                } else if resp.hovered() {
                    egui::Color32::from_gray(160)
                } else {
                    egui::Color32::from_gray(110)
                };
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    egui::Stroke::new(TILE_BORDER, color),
                    egui::StrokeKind::Outside,
                );
            }
        });
    }
}

/// A drag on a tile moves what every tile shows, as grabbing the photo
/// would: the square moves against the drag, by the photo it covers.
fn drag_tile_square(app: &App, tile: f32, delta: egui::Vec2, out: &mut FrameOutput) {
    let Some(tiles) = app.compare_tiles() else {
        return;
    };
    let Some(&(w, h)) = tiles.sizes.get(&tiles.shown) else {
        return;
    };
    if delta == egui::Vec2::ZERO {
        return;
    }
    let uv = app.compare_square_uv(w, h);
    let moved = uv.center() - delta / tile * uv.size();
    let center = compare_zoom_uv(w, h, moved, app.compare_side()).center();
    out.actions.push(UiAction::SetCompareCenter(center));
}

/// Every Compare tile's border width.
const TILE_BORDER: f32 = 4.0;

/// A band along a tile's bottom with the member's stars and its Unflagged,
/// Picked and Rejected icons, which rate and flag it as the filmstrip bar's
/// do, then its score, which explains itself on hover. The representative's
/// band says so next. While the pointer is over any other member, the band
/// carries Set as Representative there instead and a trash icon at the far
/// right. A tile too narrow for the band goes without, and one too narrow
/// for the button without it. The band sits over the tile, so a click in it
/// does not pick.
fn tile_marks(
    ui: &mut egui::Ui,
    app: &App,
    rect: egui::Rect,
    path: &std::path::Path,
    is_rep: bool,
    hovered: bool,
    out: &mut FrameOutput,
) {
    // Its stars, flags and buttons edit, so a read-only folder turns them
    // off. A search's photos have only the stars and flags.
    super::markable(ui, app, |ui| {
        tile_marks_in(ui, app, rect, path, is_rep, hovered, out);
    });
}

fn tile_marks_in(
    ui: &mut egui::Ui,
    app: &App,
    rect: egui::Rect,
    path: &std::path::Path,
    is_rep: bool,
    hovered: bool,
    out: &mut FrameOutput,
) {
    let colors = theme::colors(ui.ctx());
    let star_w = font_size::px(ui.style(), 16.0);
    let pad = font_size::px(ui.style(), 4.0);
    let score = app.member_score(path);
    let font = egui::FontId::proportional(font_size::px(ui.style(), 12.0));
    // The band is dark in every theme, so the score is light, dimmed when
    // stale as `grid::score_color` dims it.
    let galley = score.map(|(s, stale)| {
        let color = egui::Color32::from_white_alpha(if stale { 110 } else { 230 });
        ui.painter()
            .layout_no_wrap(s.value.to_string(), font.clone(), color)
    });
    let score_w = galley.as_ref().map_or(0.0, |g| g.size().x + pad);
    // Five stars, a gap, then the three flag states.
    let marks_w = 8.0 * star_w + pad;
    if rect.width() < marks_w + score_w + 2.0 * pad {
        return;
    }
    let t = crate::i18n::t();
    let tools = hovered && !is_rep && !app.on_results();
    let band_h = form::compact_button_height(ui).max(star_w) + pad;
    let band = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - band_h),
        rect.right_bottom(),
    );
    ui.painter()
        .rect_filled(band, 0.0, egui::Color32::from_black_alpha(150));
    let y = band.center().y;
    let current = app.member_rating(path);
    for i in 0..5u8 {
        let n = i + 1;
        let r = egui::Rect::from_center_size(
            egui::pos2(band.left() + pad + star_w * (i as f32 + 0.5), y),
            egui::vec2(star_w, star_w),
        );
        let resp = ui.interact(
            r,
            egui::Id::new(("tile_star", path, i)),
            egui::Sense::click(),
        );
        let filled = n <= current;
        let color = if filled {
            colors.star
        } else if resp.hovered() {
            colors.star.gamma_multiply(0.6)
        } else {
            egui::Color32::from_white_alpha(170)
        };
        ui.painter().text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            if filled { "\u{2605}" } else { "\u{2606}" },
            egui::FontId::proportional(font_size::px(ui.style(), 14.0)),
            color,
        );
        if resp.clicked() {
            // Clicking the current rating clears it, as in the filmstrip bar.
            let stars = if n == current { 0 } else { n };
            out.actions.push(UiAction::RateGroupMember {
                path: path.to_path_buf(),
                stars,
            });
        }
    }
    let flag = app.member_flag(path);
    for (i, f) in super::toolbar::FLAG_STATES.into_iter().enumerate() {
        let r = egui::Rect::from_center_size(
            egui::pos2(band.left() + 2.0 * pad + star_w * (5.5 + i as f32), y),
            egui::vec2(star_w, star_w),
        );
        let resp = ui.interact(
            r,
            egui::Id::new(("tile_flag", path, i)),
            egui::Sense::click(),
        );
        let set = flag == f;
        let coverage = if set {
            FlagCoverage::All
        } else {
            FlagCoverage::None
        };
        // The band is dark in every theme, so Unflagged is white on it.
        let colors = (egui::Color32::WHITE, egui::Color32::from_white_alpha(170));
        super::paint_flag_mark(ui, r, f, coverage, colors, resp.hovered());
        let resp = resp.on_hover_text((crate::i18n::t().set_flag_tip)(crate::app::flag_name(f)));
        if resp.clicked() && !set {
            out.actions.push(UiAction::FlagGroupMember {
                path: path.to_path_buf(),
                flag: f,
            });
        }
    }
    let mut x = band.left() + 3.0 * pad + 8.0 * star_w;
    if let (Some((score, stale)), Some(galley)) = (score, galley) {
        let at = egui::pos2(x, y - galley.size().y / 2.0);
        let hit = egui::Rect::from_min_size(at, galley.size());
        ui.painter().galley(at, galley, egui::Color32::WHITE);
        ui.interact(
            hit,
            egui::Id::new(("tile_score", path)),
            egui::Sense::hover(),
        )
        .on_hover_text(super::grid::score_tip(score, stale));
        x += score_w;
    }
    let mut right = band.right() - pad;
    if tools {
        let r = egui::Rect::from_min_max(
            egui::pos2(right - star_w, y - star_w / 2.0),
            egui::pos2(right, y + star_w / 2.0),
        );
        let enabled = app.delete_available();
        let resp = ui.interact(
            r,
            egui::Id::new(("tile_trash", path)),
            if enabled {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        let color = if !enabled {
            egui::Color32::from_white_alpha(70)
        } else if resp.hovered() {
            colors.danger
        } else {
            egui::Color32::from_white_alpha(200)
        };
        paint_trash(ui.painter(), r, color);
        if resp.on_hover_text(t.delete).clicked() {
            out.actions.push(UiAction::DeleteMember(path.to_path_buf()));
        }
        right = r.left() - pad;
    }
    if is_rep {
        let g = ui
            .painter()
            .layout_no_wrap(t.representative.to_string(), font, colors.selection);
        if x + g.size().x <= right {
            ui.painter()
                .galley(egui::pos2(x, y - g.size().y / 2.0), g, egui::Color32::WHITE);
        }
    } else if tools
        && !app.comparing_selection()
        && x + form::compact_button_width(ui, t.set_as_rep) <= right
    {
        let mut start = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_x_y_ranges(x..=right, band.y_range()))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let set = Button {
            label: t.set_as_rep,
            role: Role::Primary,
            enabled: true,
        };
        if form::compact_button(&mut start, &set).clicked() {
            out.actions
                .push(UiAction::SetMemberAsRep(path.to_path_buf()));
        }
    }
}

/// A trash can drawn into `rect`: lid, handle and a tapered bin with two
/// ribs, with strokes so it needs no font coverage.
fn paint_trash(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let at = |x: f32, y: f32| rect.min + egui::vec2(x * rect.width(), y * rect.height());
    let stroke = egui::Stroke::new((rect.width() * 0.09).max(1.2), color);
    painter.line_segment([at(0.12, 0.24), at(0.88, 0.24)], stroke);
    painter.add(egui::Shape::line(
        vec![at(0.38, 0.24), at(0.38, 0.1), at(0.62, 0.1), at(0.62, 0.24)],
        stroke,
    ));
    painter.add(egui::Shape::line(
        vec![
            at(0.22, 0.32),
            at(0.28, 0.92),
            at(0.72, 0.92),
            at(0.78, 0.32),
        ],
        stroke,
    ));
    painter.line_segment([at(0.42, 0.42), at(0.43, 0.8)], stroke);
    painter.line_segment([at(0.58, 0.42), at(0.57, 0.8)], stroke);
}

/// Outline on the shown photo of the square the tiles zoom into. A
/// drag that starts inside it moves it, and one that starts elsewhere on
/// the photo centers it under the pointer and carries it along. egui claims
/// both presses so the Loupe does not pan.
fn compare_zoom_marker(ui: &egui::Ui, app: &mut App, central: egui::Rect) {
    let Some(tiles) = app.compare_tiles() else {
        return;
    };
    let Some(&(w, h)) = tiles.sizes.get(&tiles.shown) else {
        return;
    };
    let uv = app.compare_square_uv(w, h);
    let rect = egui::Rect::from_two_pos(
        app.loupe_tex_to_screen(central, uv.min.x, uv.min.y),
        app.loupe_tex_to_screen(central, uv.max.x, uv.max.y),
    );
    // Beneath the square's own area, so a press on the square reaches it.
    // Held Space leaves the photo to the Loupe, which pans on Space+drag.
    let photo = (!app.space_down).then(|| {
        egui::Area::new(egui::Id::new("compare_zoom_photo"))
            .order(egui::Order::Middle)
            .fixed_pos(central.min)
            .show(ui.ctx(), |ui| {
                ui.allocate_exact_size(central.size(), egui::Sense::click_and_drag())
                    .1
            })
            .inner
    });
    let photo_dragged = photo.as_ref().is_some_and(|p| p.dragged());
    let resp = egui::Area::new(egui::Id::new("compare_zoom_marker"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ui.ctx(), |ui| {
            ui.allocate_exact_size(rect.size(), egui::Sense::click_and_drag())
                .1
        })
        .inner;
    let marker_hovered = resp.hovered() || resp.dragged();
    app.set_compare_hover(
        marker_hovered,
        marker_hovered || photo.as_ref().is_some_and(|p| p.hovered()) || photo_dragged,
    );
    // A click anywhere on the photo, the square included, centers the
    // square there, and so does each frame of a drag off the square.
    let centered_at = if resp.clicked() {
        resp.interact_pointer_pos()
    } else if let Some(p) = photo.filter(|p| p.clicked() || p.dragged()) {
        p.interact_pointer_pos()
    } else {
        None
    };
    if let Some(p) = centered_at {
        let (u, v) = app.loupe_screen_to_tex(central, p);
        let side = app.compare_side();
        app.place_compare_center(compare_zoom_uv(w, h, egui::pos2(u, v), side).center());
        ui.ctx().request_repaint();
    }
    if photo_dragged {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if let Some(p) = resp.interact_pointer_pos() {
            let (u0, v0) = app.loupe_screen_to_tex(central, p - resp.drag_delta());
            let (u1, v1) = app.loupe_screen_to_tex(central, p);
            // Store the clamped center, so dragging past an edge and back
            // moves the square at once rather than after the overshoot.
            let side = app.compare_side();
            app.place_compare_center(
                compare_zoom_uv(w, h, uv.center() + egui::vec2(u1 - u0, v1 - v0), side).center(),
            );
            ui.ctx().request_repaint();
        }
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let rect = {
        let uv = app.compare_square_uv(w, h);
        egui::Rect::from_two_pos(
            app.loupe_tex_to_screen(central, uv.min.x, uv.min.y),
            app.loupe_tex_to_screen(central, uv.max.x, uv.max.y),
        )
    };
    let painter = ui.painter_at(central);
    // Dark under light, so the square reads on bright and dark photos.
    painter.rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(3.0f32, egui::Color32::from_black_alpha(160)),
        egui::StrokeKind::Middle,
    );
    painter.rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(1.5f32, egui::Color32::WHITE),
        egui::StrokeKind::Middle,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn landscape() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(300.0, 200.0))
    }

    fn inside(r: egui::Rect, guides: &[Vec<egui::Pos2>]) -> bool {
        guides.iter().flatten().all(|p| r.expand(0.01).contains(*p))
    }

    #[test]
    fn each_overlay_draws_its_guides_inside_the_crop() {
        let r = landscape();
        let count = |o| crop_guides(o, r).len();
        assert_eq!(count(CropOverlay::None), 0);
        assert_eq!(count(CropOverlay::Thirds), 4);
        assert_eq!(count(CropOverlay::Golden), 4);
        assert_eq!(count(CropOverlay::Diagonal), 4);
        // 200 / 8 = 25 pt cells: 11 verticals across 300, 7 horizontals.
        assert_eq!(count(CropOverlay::Grid), 18);
        for o in [
            CropOverlay::Thirds,
            CropOverlay::Grid,
            CropOverlay::Golden,
            CropOverlay::Diagonal,
            CropOverlay::Spiral,
        ] {
            assert!(inside(r, &crop_guides(o, r)), "{o:?} stays in the box");
        }
    }

    #[test]
    fn golden_lines_sit_at_the_golden_section() {
        let r = landscape();
        let x = crop_guides(CropOverlay::Golden, r)[0][0].x;
        assert!((x - (10.0 + 300.0 * 0.381_966)).abs() < 0.01);
    }

    #[test]
    fn spiral_is_one_unbroken_curve_from_the_corner_inward() {
        let r = landscape();
        let guides = crop_guides(CropOverlay::Spiral, r);
        let spiral = guides.last().unwrap();
        assert!(
            (spiral[0] - r.left_bottom()).length() < 0.01,
            "starts at a corner"
        );
        for pair in spiral.windows(2) {
            assert!((pair[1] - pair[0]).length() < 40.0, "no jumps between arcs");
        }
        let end = *spiral.last().unwrap();
        assert!(r.shrink(20.0).contains(end), "winds into the box");
    }
}
