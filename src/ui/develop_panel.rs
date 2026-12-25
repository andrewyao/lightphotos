use super::*;

use super::form::{self, Button, Form, Role};
use crate::app::{
    App, CaState, CropAspect, CropOrientation, CropOverlay, DevelopScope, DevelopTab, FocusLevel,
    RailItem, Region, SliderStep, StraightenTool,
};
use crate::develop::curve::{Channel, Curve, ToneCurve};
use crate::develop::{Adjustments, Mask};

/// The right-hand Develop panel, with sliders in Lightroom's order. Pushes one
/// `SetAdjustments` only on frames where a slider changed. Double-clicking a
/// slider resets it to 0.
pub(super) fn draw_develop_panel(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    egui::Panel::right("develop")
        .resizable(true)
        .default_size(340.0)
        .show_inside(ui, |ui| {
            // Scroll rather than overflow, which would push the Loupe's
            // bottom panels off the window when the rows outgrow its height.
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Every control on every page edits.
                    super::editable(ui, app, |ui| match app.develop_tab() {
                        DevelopTab::Sliders => draw_sliders_tab(ui, app, out),
                        DevelopTab::Crop => draw_crop_tab(ui, app, out),
                        DevelopTab::Masks => draw_masks_tab(ui, app, out),
                    })
                });
            region_focus_marker(ui, app, Region::Develop);
        });
}

/// The rail of page icons at the window's right edge. It is its own panel,
/// outside Develop, so it stays on screen to bring a page back after its own
/// icon turned it off.
/// The home page draws it with every icon off, as a placeholder.
pub(super) fn draw_develop_rail(
    ui: &mut egui::Ui,
    app: &App,
    enabled: bool,
    out: &mut FrameOutput,
) {
    let panel = egui::Panel::right("develop_rail")
        .resizable(false)
        .exact_size(rail_width(ui))
        .frame(egui::Frame::NONE.fill(ui.visuals().panel_fill))
        .show_inside(ui, |ui| develop_rail(ui, app, enabled, out));
    tour::anchor(ui.ctx(), tour::TourStep::RailLoupe, panel.response.rect);
}

/// Presets, Sliders, Crop, Cleanup, the group's Compare pane, Info and
/// Export as a column of icons, the one on screen lit. Compare is greyed out unless the
/// photo is in a group or among the photos Compare opened on. Crop, Cleanup
/// and Compare work on the Loupe's photo, so the Grid's rail leaves them out.
fn develop_rail(ui: &mut egui::Ui, app: &App, live: bool, out: &mut FrameOutput) {
    let margin = font_size::px(ui.style(), RAIL_MARGIN);
    let inner = ui.max_rect().shrink(margin);
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        ui.spacing_mut().item_spacing.y = margin;
        let t = t();
        let lit = app.rail_lit();
        let in_group = app.has_compare_set();
        let loupe = app.mode() == ViewMode::Loupe;
        for (item, tip, enabled) in [
            (RailItem::Presets, t.presets, live),
            (RailItem::Develop(DevelopTab::Sliders), t.tab_sliders, live),
            (RailItem::Develop(DevelopTab::Crop), t.tab_crop, live),
            (RailItem::Develop(DevelopTab::Masks), t.tab_masks, live),
            (RailItem::GroupCompare, t.view_compare, live && in_group),
            (RailItem::Info, t.info_tab_tip, live),
            (RailItem::Export, t.export_jpg_tip, live),
        ] {
            if !loupe && !item.in_grid() {
                continue;
            }
            let tip = if enabled || !live {
                tip
            } else {
                t.view_compare_needs_group
            };
            let button =
                ui.add_enabled_ui(enabled, |ui| rail_button(ui, item, tip, lit == Some(item)));
            if button.inner.clicked() {
                out.actions.push(UiAction::ClickRail(item));
            }
            let stop = match item {
                RailItem::Develop(DevelopTab::Sliders) => Some(tour::TourStep::RailAdjust),
                RailItem::Info => Some(tour::TourStep::RailInfo),
                RailItem::Export => Some(tour::TourStep::RailExport),
                _ => None,
            };
            if let Some(stop) = stop {
                tour::anchor(ui.ctx(), stop, button.inner.rect);
            }
        }
    });
}

/// How wide the rail is: one icon and its margins.
fn rail_width(ui: &egui::Ui) -> f32 {
    font_size::px(ui.style(), RAIL_BUTTON + 2.0 * RAIL_MARGIN)
}

const RAIL_BUTTON: f32 = 36.0;
const RAIL_MARGIN: f32 = 6.0;

fn rail_id(item: RailItem) -> egui::Id {
    egui::Id::new(("develop_rail", item))
}

/// Where the rail drew `item`'s icon last frame, for tests that click it.
#[cfg(test)]
pub(crate) fn rail_button_rect(ctx: &egui::Context, item: RailItem) -> Option<egui::Rect> {
    ctx.read_response(rail_id(item)).map(|r| r.rect)
}

/// One of `develop_rail`'s icons, painted in strokes like
/// `eyedropper_button` so it follows the theme.
fn rail_button(ui: &mut egui::Ui, item: RailItem, tip: &str, selected: bool) -> egui::Response {
    let tip = crate::i18n::keys(tip);
    let tip = tip.as_ref();
    let side = font_size::px(ui.style(), RAIL_BUTTON);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let response = ui.interact(rect, rail_id(item), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, tip)
    });
    let visuals = ui.style().interact_selectable(&response, selected);
    let painter = ui.painter();
    if selected || response.hovered() {
        painter.rect_filled(rect, 6.0, visuals.weak_bg_fill);
    }
    paint_rail_icon(
        painter,
        rect.center(),
        font_size::px(ui.style(), 1.0),
        item,
        visuals.fg_stroke.color,
    );
    response
        .on_hover_text(tip)
        .on_disabled_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Paint `item`'s icon centred on `c`, `u` points to a unit, in `color`.
/// The tour draws them too, to show the Loupe's icons from the Grid.
pub(super) fn paint_rail_icon(
    painter: &egui::Painter,
    c: egui::Pos2,
    u: f32,
    item: RailItem,
    color: egui::Color32,
) {
    let p = |x: f32, y: f32| egui::pos2(c.x + x * u, c.y + y * u);
    let stroke = egui::Stroke::new(1.6 * u, color);
    let frame = |x0: f32, y0: f32, x1: f32, y1: f32| {
        painter.rect_stroke(
            egui::Rect::from_min_max(p(x0, y0), p(x1, y1)),
            0.8 * u,
            stroke,
            egui::StrokeKind::Middle,
        );
    };
    match item {
        RailItem::Presets => {
            painter.circle_stroke(p(-3.5, 0.0), 7.0 * u, stroke);
            painter.circle_stroke(p(3.5, 0.0), 7.0 * u, stroke);
        }
        // A lowercase i in a circle.
        RailItem::Info => {
            painter.circle_stroke(c, 10.0 * u, stroke);
            painter.line_segment([p(0.0, -1.5), p(0.0, 5.5)], stroke);
            painter.circle_filled(p(0.0, -5.0), 1.2 * u, stroke.color);
        }
        // Three faders, each with its knob at a different height.
        RailItem::Develop(DevelopTab::Sliders) => {
            for (y, knob) in [(-6.0, 3.0), (0.0, -4.0), (6.0, 1.0)] {
                painter.line_segment([p(-9.0, y), p(9.0, y)], stroke);
                painter.line_segment([p(knob, y - 3.0), p(knob, y + 3.0)], stroke);
            }
        }
        // Two corner brackets crossing, as a crop tool's marks do.
        RailItem::Develop(DevelopTab::Crop) => {
            painter.add(egui::Shape::line(
                vec![p(-5.0, -10.0), p(-5.0, 5.0), p(10.0, 5.0)],
                stroke,
            ));
            painter.add(egui::Shape::line(
                vec![p(-10.0, -5.0), p(5.0, -5.0), p(5.0, 10.0)],
                stroke,
            ));
        }
        // An eraser leaning to the right on a baseline, a band across it
        // where the rubber tip starts.
        RailItem::Develop(DevelopTab::Masks) => {
            painter.add(egui::Shape::closed_line(
                vec![p(-10.0, 1.5), p(0.0, -8.5), p(7.0, -1.5), p(-3.0, 8.5)],
                stroke,
            ));
            painter.line_segment([p(-5.0, -3.5), p(2.0, 3.5)], stroke);
            painter.line_segment([p(-3.0, 8.5), p(10.0, 8.5)], stroke);
        }
        // A large frame beside a column of three small ones, as the Compare
        // pane sets the group beside the photo.
        RailItem::GroupCompare => {
            frame(-10.0, -7.0, 2.0, 7.0);
            for top in [-7.0, -2.0, 3.0] {
                frame(4.5, top, 10.0, top + 4.0);
            }
        }
        // An arrow rising out of an open tray.
        RailItem::Export => {
            painter.add(egui::Shape::line(
                vec![
                    p(-5.0, -2.0),
                    p(-9.0, -2.0),
                    p(-9.0, 9.0),
                    p(9.0, 9.0),
                    p(9.0, -2.0),
                    p(5.0, -2.0),
                ],
                stroke,
            ));
            painter.line_segment([p(0.0, 4.0), p(0.0, -10.0)], stroke);
            painter.add(egui::Shape::line(
                vec![p(-4.0, -6.0), p(0.0, -10.0), p(4.0, -6.0)],
                stroke,
            ));
        }
    }
}

/// Crop mode's controls: Reset, rotation, straighten, the ratio and its
/// orientation, and the crop's size in pixels. Nothing saves until Enter,
/// which saves and goes back, as in Lightroom; Esc discards.
fn draw_crop_tab(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let (Some(aspect), Some(orientation)) = (app.crop_aspect(), app.crop_orientation()) else {
        return;
    };
    form::page_heading(ui, t.tab_crop, |ui| {
        if ui.button(t.reset).clicked() {
            out.actions.push(UiAction::ResetCrop);
        }
    });
    form::page(ui, |ui| {
        let form = Form::stacked();
        form.section(ui, "", |ui| {
            form.row(ui, t.crop_rotate, |ui| {
                ui.horizontal(|ui| {
                    for (label, tip, clockwise) in [
                        (t.crop_left, t.menu.rotate_left, false),
                        (t.crop_right, t.menu.rotate_right, true),
                    ] {
                        let b = form::Button {
                            label,
                            role: form::Role::Cancel,
                            enabled: true,
                        };
                        if form::button(ui, &b).on_hover_text(tip).clicked() {
                            out.actions.push(UiAction::Rotate(clockwise));
                        }
                    }
                });
            });
            form.row(ui, t.crop_straighten, |ui| {
                let tool_on = app.straighten_tool() != StraightenTool::Off;
                let angle = app.crop_straighten().unwrap_or(0.0);
                // Filled while the tool is on, as a pressed toggle.
                let role = if tool_on { Role::Primary } else { Role::Cancel };
                let tool = Button::new(t.crop_straighten_tool, role);
                if form::button(ui, &tool).clicked() {
                    out.actions.push(UiAction::ToggleStraightenTool);
                }
                // The angle and Reset get their own line, so the row never
                // outgrows a narrow panel.
                ui.horizontal(|ui| {
                    ui.label(format!("{angle:+.1}\u{b0}"));
                    if angle != 0.0
                        && form::button(ui, &Button::new(t.reset, Role::Cancel)).clicked()
                    {
                        out.actions.push(UiAction::ResetStraighten);
                    }
                });
                if tool_on {
                    form::hint(ui, t.crop_straighten_hint);
                }
            });
            form.row(ui, t.crop_aspect, |ui| {
                let aspects = [
                    (CropAspect::Original, t.crop_original, None),
                    (CropAspect::Custom, t.crop_custom, None),
                    (CropAspect::R4x3, "4:3", None),
                    (CropAspect::R16x9, "16:9", None),
                    (CropAspect::Square, "1:1", None),
                ];
                // Picking the current ratio again re-centers its box.
                if let Some(choice) = form::segmented(ui, &aspects, aspect) {
                    out.actions.push(UiAction::SetCropAspect(choice));
                }
            });
            form.row(ui, t.crop_orientation, |ui| {
                let orientable = !matches!(aspect, CropAspect::Custom | CropAspect::Square);
                ui.add_enabled_ui(orientable, |ui| {
                    let choices = [
                        (CropOrientation::Horizontal, t.crop_horizontal, None),
                        (CropOrientation::Vertical, t.crop_vertical, None),
                    ];
                    let picked = form::segmented(ui, &choices, orientation);
                    if let Some(choice) = picked.filter(|&c| c != orientation) {
                        out.actions.push(UiAction::SetCropOrientation(choice));
                    }
                });
            });
            form.row(ui, t.crop_overlay, |ui| {
                let overlays = [
                    (CropOverlay::Thirds, t.crop_thirds, None),
                    (CropOverlay::Grid, t.crop_grid, None),
                    (CropOverlay::Golden, t.crop_golden, None),
                    (CropOverlay::Diagonal, t.crop_diagonal, None),
                    (CropOverlay::Spiral, t.crop_spiral, None),
                    (CropOverlay::None, t.crop_overlay_none, None),
                ];
                let current = app.crop_overlay();
                let picked = form::segmented(ui, &overlays, current);
                if let Some(choice) = picked.filter(|&c| c != current) {
                    out.actions.push(UiAction::SetCropOverlay(choice));
                }
            });
            if let Some((w, h)) = app.crop_pixel_size() {
                form.row(ui, t.crop_size, |ui| {
                    ui.label(format!("{w} \u{d7} {h}"));
                });
            }
        });
    });
}

/// The Develop header with Reset, a row of Auto Tone and B&W, and
/// every tone, color, and detail slider in Lightroom's order. With nothing
/// selected every control is off; with several photos selected each slider
/// is a row of step buttons that move every photo from its own value.
fn draw_sliders_tab(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let scope = app.develop_scope();
    let live = scope != DevelopScope::None;
    // Only one photo has values to show. Defaults keep the previous photo's
    // values off the panel when nothing, or several, are selected.
    let mut adj = match scope {
        DevelopScope::One => app.current_adjustments(),
        DevelopScope::None | DevelopScope::Many => Adjustments::default(),
    };
    form::page_heading(ui, t.tab_sliders, |ui| {
        if ui.add_enabled(live, egui::Button::new(t.reset)).clicked() {
            out.actions.push(UiAction::ResetAdjustments);
            out.actions.push(UiAction::Focus(Region::Develop));
        }
    });
    form::page(ui, |ui| {
        // Only this page has the histogram: Crop and Masks work on the frame,
        // not its tones.
        match scope {
            DevelopScope::One => draw_histogram(ui, app),
            DevelopScope::None => histogram_note(ui, t.no_photo_selected),
            DevelopScope::Many => histogram_note(ui, t.multiple_photos_selected),
        }
        draw_exposure_row(ui, app, scope == DevelopScope::One);
        ui.add_space(6.0);
        ui.add_enabled_ui(live, |ui| draw_sliders_body(ui, app, scope, &mut adj, out));
    });
}

/// Everything under the histogram on the Sliders page.
fn draw_sliders_body(
    ui: &mut egui::Ui,
    app: &App,
    scope: DevelopScope,
    adj: &mut Adjustments,
    out: &mut FrameOutput,
) {
    let t = t();
    let view = app.slider_view();
    // `interacted_idx` is the slider the mouse touched this frame, so the
    // keyboard cursor can follow it.
    let mut changed = false;
    let mut interacted_idx: Option<usize> = None;
    let focus_idx = if app.focus() == Region::Develop && app.focus_level() == FocusLevel::Entered {
        Some(app.develop_focus())
    } else {
        None
    };

    ui.horizontal(|ui| {
        let auto = ui
            .button(t.auto_tone)
            .on_hover_text(crate::i18n::keys(t.auto_tone_tip));
        if auto.clicked() {
            out.actions.push(UiAction::AutoTone);
            out.actions.push(UiAction::Focus(Region::Develop));
        }
        // Lightroom's B&W treatment, as the full desaturation that preset
        // import maps `ConvertToGrayscale` to.
        let mono = view.monochrome;
        if ui
            .add(egui::Button::new(t.black_and_white).selected(mono))
            .on_hover_text(crate::i18n::keys(t.black_and_white_tip))
            .clicked()
        {
            out.actions.push(UiAction::ToggleBlackAndWhite);
            out.actions.push(UiAction::Focus(Region::Develop));
        }
    });
    form::divider(ui);
    ui.spacing_mut().item_spacing.y = font_size::px(ui.style(), form::SLIDER_GAP);

    let one = scope == DevelopScope::One;
    // Headers go by what an open section would show, so a folded one keeps
    // its header.
    let unfolded = crate::develop::SliderView {
        collapsed: crate::develop::Sections::NONE,
        ..view
    };
    let open = |section| !view.collapsed.contains(section);
    let mut section = None;
    for (idx, s) in crate::develop::SLIDERS.iter().enumerate() {
        if !s.shown(unfolded) {
            continue;
        }
        if section != Some(s.section) {
            if section.is_some() {
                form::divider(ui);
            }
            // Lightroom puts the curve right after Presence. Several photos
            // have no one curve to bend, so it is off for them.
            if section == Some(crate::develop::Section::Presence) {
                changed |= ui
                    .add_enabled_ui(one, |ui| {
                        draw_curve_section(ui, app, one, &mut adj.curve, out)
                    })
                    .inner;
                form::divider(ui);
            }
            // And Optics between Detail and the effects.
            if s.section == crate::develop::Section::Vignette {
                draw_optics(ui, app, scope, out);
                form::divider(ui);
            }
            section = Some(s.section);
            let toggle = form::collapsing_header(ui, t.section(s.section), open(s.section), |ui| {
                match s.section {
                    // The picker samples the Loupe's photo.
                    crate::develop::Section::WhiteBalance
                        if one && app.mode() == ViewMode::Loupe =>
                    {
                        let picker = eyedropper_button(ui, app.wb_picker_active())
                            .on_hover_text(t.pick_gray_tip);
                        if picker.clicked() {
                            out.actions.push(UiAction::ToggleWbPicker);
                        }
                    }
                    _ => {}
                }
            });
            if toggle {
                out.actions.push(UiAction::ToggleSection(s.section));
            }
            if !open(s.section) {
                continue;
            }
            if s.section == crate::develop::Section::ColorMixer {
                let choices = crate::develop::ColorAxis::ALL.map(|a| (a, t.color_axis(a), None));
                let picked = form::segmented(ui, &choices, view.mixer_axis);
                if let Some(axis) = picked.filter(|&a| a != view.mixer_axis) {
                    out.actions.push(UiAction::SetMixerAxis(axis));
                }
            }
            // Several photos have no one wheel position to drag.
            if s.section == crate::develop::Section::ColorGrading {
                changed |=
                    super::grade_wheel::grade_wheels(ui, &mut adj.grade, view.grade_zone, one, out);
            }
        }
        if !open(s.section) {
            continue;
        }
        let focused = focus_idx == Some(idx);
        let interacted = if scope == DevelopScope::Many {
            match step_slider_row(ui, t.slider(s.id), s.default, focused) {
                Some(step) => {
                    out.actions.push(UiAction::StepSlider(idx, step));
                    true
                }
                None => false,
            }
        } else {
            let field = (s.field)(adj);
            let (c, i) = develop_slider(
                ui,
                t.slider(s.id),
                field,
                s.range.clone(),
                s.default,
                s.decimals,
                focused,
                rail_colors(s.id),
            );
            changed |= c;
            i
        };
        if interacted {
            interacted_idx = Some(idx);
        }
    }

    if changed {
        out.actions.push(UiAction::SetAdjustments(Box::new(*adj)));
    }
    if let Some(idx) = interacted_idx {
        out.actions.push(UiAction::FocusDevelop(idx));
    }
}

/// Remove Chromatic Aberration, ticked for all, some or none of the photos.
fn draw_optics(ui: &mut egui::Ui, app: &App, scope: DevelopScope, out: &mut FrameOutput) {
    let t = t();
    let optics = crate::develop::Section::Optics;
    let open = !app.slider_view().collapsed.contains(optics);
    if form::collapsing_header(ui, t.section(optics), open, |_| {}) {
        out.actions.push(UiAction::ToggleSection(optics));
    }
    if !open {
        return;
    }
    let state = if scope == DevelopScope::None {
        CaState::Off
    } else {
        app.remove_ca_state()
    };
    let clicked = ui
        .add_enabled_ui(!app.remove_ca_pending_here(), |ui| {
            tri_state_checkbox(ui, state, t.remove_ca)
        })
        .inner
        .on_hover_text(t.remove_ca_tip)
        .clicked();
    if clicked {
        // Off or mixed turns every photo on; all on turns them all off.
        out.actions
            .push(UiAction::SetRemoveCa(state != CaState::On));
    }
}

/// A checkbox for a setting that can be on for some photos and off for
/// others: empty when off for all, a grey tick when mixed, a solid tick when
/// on for all. Returns the response for the box and its label together.
fn tri_state_checkbox(ui: &mut egui::Ui, state: CaState, label: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let mut checked = state != CaState::Off;
        let tick = ui
            .scope(|ui| {
                if state == CaState::Mixed {
                    let weak = ui.visuals().weak_text_color();
                    let w = &mut ui.visuals_mut().widgets;
                    for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                        v.fg_stroke.color = weak;
                    }
                }
                ui.add(egui::Checkbox::without_text(&mut checked))
            })
            .inner;
        let text = ui.add(egui::Label::new(label).sense(egui::Sense::click()));
        let mut response = tick.union(text.clone());
        // `union` keeps `tick`'s click only; a click on the words counts too.
        if text.clicked() {
            response.flags |= egui::response::Flags::CLICKED;
        }
        response
    })
    .inner
}

/// One slider's row while several photos are selected: its name, then
/// buttons that lower each photo's value by a large or small step, reset it
/// to `default`, which the reset button shows, or raise it. Returns the
/// button clicked.
fn step_slider_row(
    ui: &mut egui::Ui,
    label: &str,
    default: f32,
    focused: bool,
) -> Option<SliderStep> {
    let t = t();
    let reset = default.to_string();
    let row = ui.horizontal(|ui| {
        ui.label(label);
        let mut picked = None;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Right to left, so the last button goes first.
            for step in SliderStep::ALL.into_iter().rev() {
                let (glyph, tip) = match step {
                    SliderStep::BigDown => ("\u{ab}", t.step_big_down),
                    SliderStep::Down => ("\u{2039}", t.step_down),
                    SliderStep::Reset => (reset.as_str(), t.step_reset),
                    SliderStep::Up => ("\u{203a}", t.step_up),
                    SliderStep::BigUp => ("\u{bb}", t.step_big_up),
                };
                let button = egui::Button::new(glyph)
                    .min_size(egui::vec2(font_size::px(ui.style(), 24.0), 0.0));
                let resp = ui.add(button).on_hover_text(tip);
                // The glyph is no name for a screen reader; use the tip.
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tip)
                });
                if resp.clicked() {
                    picked = Some(step);
                }
            }
        });
        picked
    });
    if focused {
        ui.painter().rect_stroke(
            row.response.rect.expand(3.0),
            2.0,
            egui::Stroke::new(2.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Outside,
        );
    }
    row.inner
}

/// One Develop slider, its value typed or dragged in the readout. Double-
/// clicking the track resets it to `default`. A `rail` paints the track as a
/// gradient between its two colors. Returns (value changed, mouse
/// interacted).
#[allow(clippy::too_many_arguments)] // one call per slider kind; a struct would only rename them
fn develop_slider(
    ui: &mut egui::Ui,
    label: &str,
    field: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default: f32,
    decimals: usize,
    focused: bool,
    rail: Option<[egui::Color32; 2]>,
) -> (bool, bool) {
    // The readout and the track can't both borrow `field`, so the readout
    // edits a copy that is written back when it changes.
    let mut typed = *field;
    let speed = (range.end() - range.start()) / 300.0;
    let readout = egui::DragValue::new(&mut typed)
        .range(range.clone())
        // Preserve fractional Auto Tone/folder store values on display. Clamping
        // would round them on first draw, producing an edit without any user
        // interaction.
        .clamp_existing_to_range(false)
        .max_decimals(decimals)
        .speed(speed);
    let track = egui::Slider::new(field, range)
        .clamping(egui::SliderClamping::Edits)
        .max_decimals(decimals);
    // A colored rail goes in a slot reserved under the slider, which then
    // draws its own rail at zero height, so the knob stays on top.
    let rail_height = ui.spacing().slider_rail_height;
    let slot = rail.map(|_| ui.painter().add(egui::Shape::Noop));
    let (track, value) = ui
        .scope(|ui| {
            if rail.is_some() {
                ui.spacing_mut().slider_rail_height = 0.0;
            }
            form::slider(
                ui,
                label,
                |ui| {
                    ui.scope(|ui| {
                        ui.visuals_mut().button_frame = false;
                        ui.spacing_mut().button_padding.x = 0.0;
                        ui.add(readout)
                    })
                    .inner
                },
                track,
            )
        })
        .inner;
    if let (Some(slot), Some(ends)) = (slot, rail) {
        let rect = egui::Rect::from_center_size(
            track.rect.center(),
            egui::vec2(track.rect.width(), rail_height),
        );
        ui.painter().set(slot, gradient_rail(rect, ends));
    }
    let mut changed = track.changed();
    if value.changed() {
        *field = typed;
        changed = true;
    }
    if track.double_clicked() {
        *field = default;
        changed = true;
    }
    if focused {
        ui.painter().rect_stroke(
            track.rect.union(value.rect).expand(3.0),
            2.0,
            egui::Stroke::new(2.0f32, theme::colors(ui.ctx()).cursor),
            egui::StrokeKind::Outside,
        );
    }
    let interacted = track.clicked()
        || track.dragged()
        || track.double_clicked()
        || value.clicked()
        || value.dragged();
    (changed, interacted)
}

/// The rail colors of a slider that shifts color, as Lightroom shows them:
/// the color the photo moves toward at each end.
fn rail_colors(id: crate::develop::SliderId) -> Option<[egui::Color32; 2]> {
    use crate::develop::SliderId;
    match id {
        SliderId::Temp => Some([
            egui::Color32::from_rgb(70, 125, 230),
            egui::Color32::from_rgb(235, 205, 60),
        ]),
        SliderId::Tint => Some([
            egui::Color32::from_rgb(70, 185, 80),
            egui::Color32::from_rgb(215, 75, 205),
        ]),
        _ => None,
    }
}

/// A horizontal rail across `rect`, fading from `ends[0]` on the left to
/// `ends[1]` on the right, with round caps in the end colors. It is one mesh
/// with no overlapping triangles, so a disabled panel's opacity dims it
/// evenly instead of brightening where a cap would cover the body.
fn gradient_rail(rect: egui::Rect, [left, right]: [egui::Color32; 2]) -> egui::Shape {
    const CAP_STEPS: u32 = 6;
    let r = rect.height() / 2.0;
    let (body, y) = (rect.shrink2(egui::vec2(r, 0.0)), rect.center().y);
    // Columns left to right, each an x, a half-height and a color: the left
    // cap from its tip to the body, then the right cap from the body to its tip.
    let cap = |k: u32| {
        let t = k as f32 / CAP_STEPS as f32 * std::f32::consts::FRAC_PI_2;
        (r * t.cos(), r * t.sin())
    };
    let columns = (0..=CAP_STEPS)
        .map(|k| {
            let (dx, h) = cap(k);
            (body.left() - dx, h, left)
        })
        .chain((0..=CAP_STEPS).rev().map(|k| {
            let (dx, h) = cap(k);
            (body.right() + dx, h, right)
        }));
    let mut mesh = egui::Mesh::default();
    for (i, (x, h, color)) in columns.enumerate() {
        mesh.colored_vertex(egui::pos2(x, y - h), color);
        mesh.colored_vertex(egui::pos2(x, y + h), color);
        if let Some(i) = (i as u32).checked_sub(1) {
            let (a, b) = (2 * i, 2 * i + 2);
            mesh.add_triangle(a, a + 1, b + 1);
            mesh.add_triangle(a, b + 1, b);
        }
    }
    egui::Shape::mesh(mesh)
}

/// The white-balance picker's toggle: an eyedropper, painted so it can't fall
/// back to a tofu box the way an emoji glyph would. Highlighted while armed.
fn eyedropper_button(ui: &mut egui::Ui, active: bool) -> egui::Response {
    let side = font_size::px(ui.style(), 22.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            ui.is_enabled(),
            active,
            t().pick_gray,
        )
    });
    let visuals = ui.visuals();
    if active {
        ui.painter()
            .rect_filled(rect, 4.0, visuals.selection.bg_fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let color = if active {
        visuals.selection.stroke.color
    } else {
        visuals.text_color()
    };
    let u = font_size::px(ui.style(), 1.0);
    let c = rect.center();
    let p = |x: f32, y: f32| egui::pos2(c.x + x * u, c.y + y * u);
    let painter = ui.painter();
    painter.line_segment(
        [p(-6.5, 6.5), p(2.0, -2.0)],
        egui::Stroke::new(2.0 * u, color),
    );
    painter.line_segment(
        [p(-1.0, -4.5), p(4.5, 1.0)],
        egui::Stroke::new(1.6 * u, color),
    );
    painter.circle_filled(p(4.0, -4.0), 3.2 * u, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// An on/off switch: a pill with a knob that slides right when `on`.
fn toggle_switch(ui: &mut egui::Ui, on: bool, label: &str) -> egui::Response {
    let size = ui.spacing().interact_size.y * egui::vec2(2.0, 1.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), on, label)
    });
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, on);
        let visuals = ui.style().interact_selectable(&response, on);
        let rect = rect.expand(visuals.expansion);
        let radius = 0.5 * rect.height();
        ui.painter().rect(
            rect,
            radius,
            visuals.bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let center = egui::pos2(x, rect.center().y);
        ui.painter()
            .circle(center, 0.75 * radius, visuals.bg_fill, visuals.fg_stroke);
    }
    response
}

/// Masks, then Touch Up. Masks: a button per shape that arms its draw tool,
/// the photo's masks to pick from, and the picked one's sliders. Touch Up:
/// the tool toggle, brush size and feather, and the list of spots. The brush
/// only matters while the tool is armed.
fn draw_masks_tab(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    form::page_heading(ui, t.tab_masks, |_| {});
    form::page(ui, |ui| {
        let active = app.touchup_active();
        #[cfg_attr(target_arch = "wasm32", expect(unused_mut))]
        let mut labels = vec![t.masks, t.touch_up, t.spots];
        #[cfg(not(target_arch = "wasm32"))]
        let generative = app.generative_view();
        #[cfg(not(target_arch = "wasm32"))]
        if generative.is_some() {
            labels.extend([t.fill_prompt, t.fills]);
        }
        let form = Form::new(ui, &labels).spacious();
        draw_mask_section(ui, app, &form, out);
        form.section(ui, "", |ui| {
            form.row(ui, t.touch_up, |ui| {
                if toggle_switch(ui, active, t.touch_up).clicked() {
                    out.actions.push(UiAction::ToggleTouchUp);
                }
            });
        });
        ui.add_space(font_size::px(ui.style(), form::SLIDER_GAP));
        ui.spacing_mut().item_spacing.y = font_size::px(ui.style(), form::SLIDER_GAP);
        let mut radius = app.touchup_radius();
        let range = app.touchup_radius_min()..=crate::app::TOUCHUP_MAX_RADIUS;
        let size_px = format!("{:.0} px", app.touchup_radius_px());
        if brush_slider(
            ui,
            active,
            t.brush_size,
            &size_px,
            t.brush_size_tip,
            &mut radius,
            range,
        ) {
            out.actions.push(UiAction::SetTouchUpRadius(radius));
        }
        let mut feather = app.touchup_feather();
        let range = crate::app::TOUCHUP_MIN_FEATHER..=1.0;
        let percent = |v: f32| format!("{:.0}%", v * 100.0);
        if brush_slider(
            ui,
            active,
            t.feather,
            &percent(feather),
            t.feather_tip,
            &mut feather,
            range,
        ) {
            out.actions.push(UiAction::SetTouchUpFeather(feather));
        }
        let mut opacity = app.touchup_opacity();
        if brush_slider(
            ui,
            active,
            t.opacity,
            &percent(opacity),
            t.opacity_tip,
            &mut opacity,
            0.0..=1.0,
        ) {
            out.actions.push(UiAction::SetTouchUpOpacity(opacity));
        }
        if !app.current_touchups().is_empty() {
            form.section(ui, "", |ui| {
                form.row(ui, t.spots, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for i in 0..app.current_touchups().len() {
                            let label = format!("{}", i + 1);
                            if ui
                                .selectable_label(app.touchup_selected() == Some(i), label)
                                .clicked()
                            {
                                out.actions.push(UiAction::SelectTouchUp(i));
                            }
                        }
                        let delete =
                            egui::RichText::new(t.delete).color(theme::colors(ui.ctx()).danger);
                        if ui
                            .add_enabled(
                                app.touchup_selected().is_some(),
                                egui::Button::new(delete),
                            )
                            .clicked()
                        {
                            out.actions.push(UiAction::DeleteTouchUp);
                        }
                    });
                });
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(g) = generative.as_ref().filter(|g| g.on && active) {
            draw_generative(ui, &form, g, out);
        }
    });
}

/// The Generative brush's rows: the prompt, the job in flight or the stroke
/// kept from one that failed, the photo's fills, and the picked fill's
/// variants.
#[cfg(not(target_arch = "wasm32"))]
fn draw_generative(
    ui: &mut egui::Ui,
    form: &Form,
    g: &crate::app::GenerativeView,
    out: &mut FrameOutput,
) {
    use crate::app::JobView;
    let t = t();
    let mut push = |action: FillAction| out.actions.push(UiAction::Fill(action));
    let generating = matches!(g.job, JobView::Generating { .. });
    form.section(ui, "", |ui| {
        form.row(ui, t.fill_prompt, |ui| {
            let mut prompt = g.prompt.to_string();
            let field = egui::TextEdit::singleline(&mut prompt)
                .hint_text(t.fill_prompt_hint)
                .desired_width(f32::INFINITY);
            if ui.add(field).changed() {
                push(FillAction::SetPrompt(prompt));
            }
        });
        match &g.job {
            JobView::Generating { done, of, .. } => {
                form.row(ui, "", |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            t.fill_generating
                                .replace("{done}", &(done + 1).min(*of).to_string())
                                .replace("{of}", &of.to_string()),
                        );
                    });
                    if form::button(ui, &Button::new(t.cancel, Role::Cancel))
                        .on_hover_text("Esc")
                        .clicked()
                    {
                        push(FillAction::Cancel);
                    }
                });
            }
            JobView::Kept { why } => {
                form.row(ui, "", |ui| {
                    match why {
                        Some(why) => form::error(ui, why),
                        None => form::hint(ui, t.fill_kept),
                    }
                    ui.horizontal(|ui| {
                        let generate = Button {
                            enabled: g.blocked.is_none(),
                            ..Button::new(t.fill_generate, Role::Primary)
                        };
                        let generate = form::button(ui, &generate);
                        let why = g.blocked.as_deref().unwrap_or("Enter");
                        if generate
                            .on_hover_text(why)
                            .on_disabled_hover_text(why)
                            .clicked()
                        {
                            push(FillAction::Generate);
                        }
                        if form::button(ui, &Button::new(t.fill_discard, Role::Cancel))
                            .on_hover_text("Esc")
                            .clicked()
                        {
                            push(FillAction::Discard);
                        }
                    });
                });
            }
            JobView::Idle | JobView::Painting => {}
        }
        if g.pins.is_empty() {
            return;
        }
        form.row(ui, t.fills, |ui| {
            ui.horizontal_wrapped(|ui| {
                for i in 0..g.pins.len() {
                    let picked = g.picked.is_some_and(|p| p.index == i);
                    if ui.selectable_label(picked, format!("{}", i + 1)).clicked() {
                        push(FillAction::Select(i));
                    }
                }
            });
            let Some(picked) = g.picked else {
                return;
            };
            ui.horizontal(|ui| {
                let several = picked.variants > 1;
                if ui
                    .add_enabled(several, egui::Button::new("‹"))
                    .on_hover_text(t.fill_previous)
                    .clicked()
                {
                    push(FillAction::Cycle { forward: false });
                }
                ui.label(format!("{}/{}", picked.variant + 1, picked.variants));
                if ui
                    .add_enabled(several, egui::Button::new("›"))
                    .on_hover_text(t.fill_next)
                    .clicked()
                {
                    push(FillAction::Cycle { forward: true });
                }
            });
            ui.horizontal(|ui| {
                let more = Button {
                    enabled: !generating && g.blocked.is_none(),
                    ..Button::new(t.fill_generate_more, Role::Primary)
                };
                let more = form::button(ui, &more);
                let more = match &g.blocked {
                    Some(why) => more.on_disabled_hover_text(why),
                    None => more,
                };
                if more.clicked() {
                    push(FillAction::GenerateMore);
                }
                let delete = Button {
                    enabled: !generating,
                    ..Button::new(t.delete, Role::Danger)
                };
                if form::button(ui, &delete).clicked() {
                    push(FillAction::Delete);
                }
            });
        });
    });
}

/// `+ Brush` under Touch Up: lit, a drag paints a generative fill; unlit, a
/// click places a spot heal. Greyed, with the reason, where no fill can run.
#[cfg_attr(target_arch = "wasm32", expect(unused_variables))]
fn touchup_brush_button(ui: &mut egui::Ui, app: &App, label: &str, out: &mut FrameOutput) {
    // With no ComfyUI in this build, nothing could ever turn it on.
    #[cfg(not(target_arch = "wasm32"))]
    if !crate::app::COMFY_OFFERED {
        return;
    }
    let text = format!("+ {label}");
    match app.touchup_brush() {
        Ok(on) => {
            let button = ui.add(egui::Button::selectable(on, text));
            if button.on_hover_text(t().generative_tip).clicked() {
                #[cfg(not(target_arch = "wasm32"))]
                out.actions.push(UiAction::Fill(FillAction::SetOn(!on)));
            }
        }
        Err(why) => {
            ui.add_enabled(false, egui::Button::selectable(false, text))
                .on_disabled_hover_text(why);
        }
    }
}

/// The Masks section of [`draw_masks_tab`].
fn draw_mask_section(ui: &mut egui::Ui, app: &App, form: &Form, out: &mut FrameOutput) {
    use crate::app::MaskKind;
    use crate::app::{Failure, MaskStatus};
    use crate::develop::DetectTarget;
    use crate::develop::MaskShape;
    use crate::scoring::detect;
    let t = t();
    let masks = app.current_masks();
    let selected = app.selected_mask();
    let room = masks.len() < crate::develop::MAX_MASKS;
    form.section(ui, "", |ui| {
        form.row(ui, t.masks, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (kind, label, tip) in [
                    (MaskKind::Linear, t.linear_gradient, t.linear_gradient_tip),
                    (MaskKind::Radial, t.radial_gradient, t.radial_gradient_tip),
                    (MaskKind::Brush, t.brush_mask, t.brush_mask_tip),
                ] {
                    if kind == MaskKind::Brush && app.touchup_active() {
                        touchup_brush_button(ui, app, label, out);
                        continue;
                    }
                    let armed = app.mask_tool() == Some(kind);
                    let add =
                        ui.add_enabled(room, egui::Button::selectable(armed, format!("+ {label}")));
                    if add.on_hover_text(tip).clicked() {
                        // `+ Brush` always starts a new mask, as Lightroom's
                        // does, so a second click lets go of the picked mask
                        // rather than putting the Brush down.
                        if kind == MaskKind::Brush {
                            out.actions.push(UiAction::SelectMask(None));
                        }
                        if !(kind == MaskKind::Brush && armed) {
                            out.actions.push(UiAction::ToggleMaskTool(kind));
                        }
                    }
                }
                // Lightroom's Select Subject and Select Sky. Greyed, with
                // the reason, where this build has no detector.
                for (target, tip) in [
                    (DetectTarget::Subject, t.subject_mask_tip),
                    (DetectTarget::Sky, t.sky_mask_tip),
                ] {
                    let available = detect::available(target);
                    let add = ui.add_enabled(
                        room && available,
                        egui::Button::new(format!("+ {}", t.target(target))),
                    );
                    let add = if available {
                        add.on_hover_text(tip)
                    } else {
                        let why = match target {
                            DetectTarget::Subject => t.detect_needs_mac,
                            DetectTarget::Sky => t.detect_unavailable,
                        };
                        add.on_disabled_hover_text(why)
                    };
                    if add.clicked() {
                        out.actions.push(UiAction::AddDetectedMask(target));
                    }
                }
            });
            if app.brush_armed() {
                form::hint(ui, t.brush_paint_hint);
            } else if app.mask_tool().is_some() {
                form::hint(ui, t.mask_draw_hint);
            }
        });
        if masks.is_empty() {
            return;
        }
        form.row(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                for (i, m) in masks.iter().enumerate() {
                    let kind = match m.shape {
                        MaskShape::Linear { .. } => t.linear_gradient,
                        MaskShape::Radial { .. } => t.radial_gradient,
                        MaskShape::Detected { target } => t.target(target),
                        MaskShape::Brush { .. } => t.brush_mask,
                    };
                    let status = app.mask_status(i);
                    let mut label = format!("{kind} {}", i + 1);
                    if matches!(status, Some(MaskStatus::Failed(_))) {
                        label.push_str(" !");
                    }
                    let picked = ui.selectable_label(selected == Some(i), label);
                    let picked = match &status {
                        Some(MaskStatus::Detecting) => {
                            ui.add(egui::Spinner::new().size(12.0));
                            picked.on_hover_text(t.mask_detecting)
                        }
                        Some(MaskStatus::NothingFound) => {
                            picked.on_hover_text((t.detect_nothing_found)(kind))
                        }
                        Some(MaskStatus::Failed(Failure::Unsupported)) => match m.target() {
                            Some(DetectTarget::Subject) => picked.on_hover_text(t.detect_needs_mac),
                            _ => picked.on_hover_text(t.detect_unavailable),
                        },
                        Some(MaskStatus::Failed(Failure::Missing)) => {
                            picked.on_hover_text(t.detect_file_missing)
                        }
                        Some(MaskStatus::Failed(Failure::Detect(why))) => {
                            picked.on_hover_text((t.detect_failed)(kind, why))
                        }
                        Some(MaskStatus::Failed(Failure::Read(why))) => {
                            picked.on_hover_text((t.detect_read_failed)(kind, why))
                        }
                        None => picked,
                    };
                    if picked.clicked() {
                        let pick = (selected != Some(i)).then_some(i);
                        out.actions.push(UiAction::SelectMask(pick));
                    }
                }
            });
        });
        let Some((i, mask)) = selected.and_then(|i| masks.get(i).map(|m| (i, m))) else {
            return;
        };
        form.row(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut invert = mask.invert;
                if ui.checkbox(&mut invert, t.mask_invert).changed() {
                    out.actions.push(UiAction::SetMask(
                        i,
                        Mask {
                            invert,
                            ..mask.clone()
                        },
                    ));
                }
                let retry = matches!(
                    app.mask_status(i),
                    Some(MaskStatus::NothingFound)
                        | Some(MaskStatus::Failed(
                            Failure::Missing | Failure::Detect(_) | Failure::Read(_)
                        ))
                );
                if retry && ui.button(t.mask_retry).clicked() {
                    out.actions.push(UiAction::RetryDetection(i));
                }
                let delete = egui::RichText::new(t.delete).color(theme::colors(ui.ctx()).danger);
                if ui.button(delete).clicked() {
                    out.actions.push(UiAction::DeleteMask(i));
                }
            });
        });
    });
    if app.brush_armed() {
        draw_brush_controls(ui, app, out);
    }
    let Some((i, mask)) = selected.and_then(|i| masks.get(i).map(|m| (i, m))) else {
        return;
    };
    ui.add_space(font_size::px(ui.style(), form::SLIDER_GAP));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = font_size::px(ui.style(), form::SLIDER_GAP);
        let mut next = mask.clone();
        let mut changed = false;
        for s in &crate::develop::mask::LOCAL_SLIDERS {
            let field = (s.field)(&mut next.amounts);
            let (c, _) = develop_slider(
                ui,
                t.slider(s.id),
                field,
                s.range.clone(),
                0.0,
                s.decimals,
                false,
                rail_colors(s.id),
            );
            changed |= c;
        }
        if let MaskShape::Radial { feather, .. } = &mut next.shape {
            // The percent round trip isn't exact, so write the feather back
            // only when the slider actually moved. Otherwise just picking the
            // mask would push a SetMask that differs by an ulp, recording an
            // undo step and a sidecar write with no user input (UI-A-01).
            let mut percent = *feather * 100.0;
            let (c, _) = develop_slider(
                ui,
                t.feather,
                &mut percent,
                0.0..=100.0,
                50.0,
                0,
                false,
                None,
            );
            if c {
                *feather = (percent / 100.0).clamp(0.0, 1.0);
                changed = true;
            }
        }
        if changed && next != *mask {
            out.actions.push(UiAction::SetMask(i, next));
        }
    });
}

/// The mask Brush's Size, Feather, Flow and Erase, while it is armed.
fn draw_brush_controls(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let b = app.brush();
    let percent = |v: f32| format!("{:.0}%", v * 100.0);
    ui.add_space(font_size::px(ui.style(), form::SLIDER_GAP));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = font_size::px(ui.style(), form::SLIDER_GAP);
        let mut next = b;
        let size_px = format!("{:.0} px", app.brush_radius_px());
        let range =
            *crate::develop::mask::BRUSH_RADIUS_RANGE.start()..=crate::app::BRUSH_MAX_RADIUS;
        brush_slider(
            ui,
            true,
            t.brush_size,
            &size_px,
            t.brush_size_tip,
            &mut next.radius,
            range,
        );
        brush_slider(
            ui,
            true,
            t.feather,
            &percent(b.feather),
            t.feather_tip,
            &mut next.feather,
            0.0..=1.0,
        );
        brush_slider(
            ui,
            true,
            t.flow,
            &percent(b.flow),
            t.flow_tip,
            &mut next.flow,
            0.01..=1.0,
        );
        ui.checkbox(&mut next.erase, t.brush_erase)
            .on_hover_text(t.brush_erase_tip);
        if next != b {
            out.actions.push(UiAction::SetBrush(next));
        }
    });
}

/// One of the brush's sliders, with its value as text and its key and
/// scroll shortcuts on hover. Returns whether it changed.
fn brush_slider(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    readout: &str,
    tip: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    ui.add_enabled_ui(enabled, |ui| {
        let (track, _) = form::slider(
            ui,
            label,
            |ui| ui.label(egui::RichText::new(readout).color(theme::colors(ui.ctx()).value)),
            egui::Slider::new(value, range),
        );
        track.on_hover_text(tip).changed()
    })
    .inner
}

/// ISO, focal length, aperture and shutter spread across the histogram's
/// width, as Lightroom shows them, when `show` (one photo selected). The row keeps its height without EXIF
/// exposure, so the panel below doesn't jump while metadata loads or between
/// photos that have it and photos that don't.
fn draw_exposure_row(ui: &mut egui::Ui, app: &App, show: bool) {
    let font = egui::FontId::proportional(font_size::px(ui.style(), 12.0));
    let height = ui.fonts_mut(|f| f.row_height(&font)) + 6.0;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let parts = app
        .current_metadata()
        .filter(|_| show)
        .map(super::loupe::exposure_parts)
        .unwrap_or_default();
    if parts.is_empty() {
        return;
    }
    let painter = ui.painter_at(rect);
    let color = theme::colors(ui.ctx()).value;
    let inset = 4.0;
    let (left, right) = (rect.left() + inset, rect.right() - inset);
    let last = parts.len() - 1;
    for (i, part) in parts.iter().enumerate() {
        // First flush left, last flush right, the rest evenly between.
        let (x, align) = if i == 0 {
            (left, egui::Align2::LEFT_CENTER)
        } else if i == last {
            (right, egui::Align2::RIGHT_CENTER)
        } else {
            (
                left + (right - left) * i as f32 / last as f32,
                egui::Align2::CENTER_CENTER,
            )
        };
        painter.text(
            egui::pos2(x, rect.center().y),
            align,
            part,
            font.clone(),
            color,
        );
    }
}

/// The R, G, B histogram of the image after develop adjustments. `App`
/// re-bins it on every adjustment change.
fn draw_histogram(ui: &mut egui::Ui, app: &App) {
    let (painter, rect) = histogram_box(ui);
    let Some(bins) = app.histogram() else { return };
    let smoothed = smooth_bins(bins);

    // One max across all channels keeps their heights comparable.
    let max = smoothed.iter().map(bins_peak).fold(1f32, f32::max);

    let colors = [
        egui::Color32::from_rgba_unmultiplied(255, 70, 70, 120),
        egui::Color32::from_rgba_unmultiplied(70, 255, 70, 120),
        egui::Color32::from_rgba_unmultiplied(90, 120, 255, 120),
    ];
    for (ch, &color) in smoothed.iter().zip(colors.iter()) {
        // Translucent fills, so overlaps look brighter, each with an opaque
        // line along its top.
        paint_bins(&painter, rect, ch, max, color, Some(color.to_opaque()));
    }
}

/// The empty histogram box with `note` in its middle, in place of a
/// histogram when no one photo is selected.
fn histogram_note(ui: &mut egui::Ui, note: &str) {
    let (painter, rect) = histogram_box(ui);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        note,
        egui::FontId::proportional(font_size::px(ui.style(), 13.0)),
        ui.visuals().weak_text_color(),
    );
}

/// The histogram's framed box, the same size whatever fills it so the panel
/// does not jump as the selection changes.
fn histogram_box(ui: &mut egui::Ui) -> (egui::Painter, egui::Rect) {
    let height = 120.0;
    let width = ui.available_width();
    let (rect, _resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let colors = theme::colors(ui.ctx());
    painter.rect_filled(rect, 3.0, colors.histogram_bg);
    painter.rect_stroke(
        rect,
        3.0,
        egui::Stroke::new(1.0f32, colors.histogram_border),
        egui::StrokeKind::Inside,
    );
    (painter, rect)
}

/// The histogram's channels with a radius-1 box blur. `recompute_histogram`
/// already spreads each sample across two bins, so tone stretches don't
/// leave a comb; the blur fills the small gaps left by strong stretches
/// without flattening peaks.
fn smooth_bins(bins: &[[f32; 256]; 3]) -> [[f32; 256]; 3] {
    bins.map(|src| {
        const R: usize = 1;
        std::array::from_fn(|i| {
            let (lo, hi) = (i.saturating_sub(R), (i + R).min(255));
            src[lo..=hi].iter().sum::<f32>() / (hi - lo + 1) as f32
        })
    })
}

/// The tallest bin, skipping 0 and 255, whose clipping spikes would flatten
/// the rest.
fn bins_peak(ch: &[f32; 256]) -> f32 {
    ch[1..255].iter().copied().fold(0.0, f32::max)
}

/// One channel as a filled area rising from `rect`'s bottom, `max` reaching
/// its top, with an optional line along the top edge.
fn paint_bins(
    painter: &egui::Painter,
    rect: egui::Rect,
    ch: &[f32; 256],
    max: f32,
    fill: egui::Color32,
    line: Option<egui::Color32>,
) {
    let x_at = |i: usize| rect.left() + (i as f32 / 255.0) * rect.width();
    let y_at = |count: f32| rect.bottom() - (count / max).min(1.0) * rect.height();
    let mut mesh = egui::Mesh::default();
    let base = rect.bottom();
    let mut top_line: Vec<egui::Pos2> = Vec::with_capacity(256);
    for (i, &count) in ch.iter().enumerate() {
        let x = x_at(i);
        let top = y_at(count);
        top_line.push(egui::pos2(x, top));
        let idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(egui::pos2(x, base), fill);
        mesh.colored_vertex(egui::pos2(x, top), fill);
        if i > 0 {
            let p = idx - 2; // previous (base, top) pair
            mesh.add_triangle(p, p + 1, idx + 1);
            mesh.add_triangle(p, idx + 1, idx);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    if let Some(color) = line {
        painter.add(egui::Shape::line(
            top_line,
            egui::Stroke::new(1.0f32, color),
        ));
    }
}

/// How close, in points before font scaling, the pointer has to be to grab
/// a curve point.
const CURVE_GRAB: f32 = 8.0;
/// A curve point's radius, in points before font scaling.
const CURVE_DOT: f32 = 4.0;
/// A channel button's side, in points before font scaling.
const CURVE_CHANNEL: f32 = 24.0;

/// Lightroom's point curve: the channel buttons, the graph, and the preset
/// and Reset row, all for the channel picked. Edits `curve` in place and
/// returns whether it changed. The picked channel is session state, kept in
/// egui's memory.
fn draw_curve_section(
    ui: &mut egui::Ui,
    app: &App,
    one: bool,
    curve: &mut ToneCurve,
    out: &mut FrameOutput,
) -> bool {
    let t = t();
    let section = crate::develop::Section::Curve;
    let open = !app.slider_view().collapsed.contains(section);
    if form::collapsing_header(ui, t.section(section), open, |_| {}) {
        out.actions.push(UiAction::ToggleSection(section));
    }
    if !open {
        return false;
    }
    let id = egui::Id::new("curve_channel");
    let mut ch: Channel = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    if let Some(picked) = curve_channels(ui, ch, curve) {
        ch = picked;
        ui.data_mut(|d| d.insert_temp(id, ch));
    }

    let color = channel_color(ui, ch);
    let bins = app.histogram().filter(|_| one);
    let mut changed = curve_graph(ui, curve.get_mut(ch), color, bins);

    let c = curve.get_mut(ch);
    ui.horizontal(|ui| {
        ui.label(t.point_curve);
        let presets = [
            (Curve::LINEAR, t.curve_linear),
            (Curve::MEDIUM_CONTRAST, t.curve_medium_contrast),
            (Curve::STRONG_CONTRAST, t.curve_strong_contrast),
        ];
        let shown = presets
            .iter()
            .find(|(p, _)| p == c)
            .map_or(t.curve_custom, |(_, label)| label);
        egui::ComboBox::from_id_salt("point_curve")
            .selected_text(shown)
            .show_ui(ui, |ui| {
                for (p, label) in presets {
                    if ui.selectable_label(*c == p, label).clicked() && *c != p {
                        *c = p;
                        changed = true;
                    }
                }
            });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let reset = Button {
                label: t.reset,
                role: Role::Cancel,
                enabled: !c.is_linear(),
            };
            if form::button(ui, &reset).clicked() {
                *c = Curve::LINEAR;
                changed = true;
            }
        });
    });
    changed
}

/// The color a channel's curve and button are drawn in. The master curve
/// takes the text color, so it reads on either theme.
fn channel_color(ui: &egui::Ui, ch: Channel) -> egui::Color32 {
    match ch {
        Channel::Rgb => ui.visuals().strong_text_color(),
        Channel::Red => egui::Color32::from_rgb(230, 70, 70),
        Channel::Green => egui::Color32::from_rgb(70, 190, 90),
        Channel::Blue => egui::Color32::from_rgb(80, 130, 240),
    }
}

/// A ring per channel in its color, underlined when picked and with a dot
/// when its curve is bent. Returns the channel clicked.
fn curve_channels(ui: &mut egui::Ui, current: Channel, curve: &ToneCurve) -> Option<Channel> {
    let t = t();
    let side = font_size::px(ui.style(), CURVE_CHANNEL);
    let mut picked = None;
    ui.horizontal(|ui| {
        for ch in Channel::ALL {
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(side, side * 1.25), egui::Sense::click());
            let color = channel_color(ui, ch);
            let center = egui::pos2(rect.center().x, rect.top() + side / 2.0);
            let r = side * 0.36;
            let width: f32 = if resp.hovered() { 2.5 } else { 2.0 };
            let painter = ui.painter();
            painter.circle_stroke(center, r, egui::Stroke::new(width, color));
            if !curve.get(ch).is_linear() {
                painter.circle_filled(center, r * 0.4, color);
            }
            if ch == current {
                let y = rect.bottom() - 1.0;
                painter.line_segment(
                    [egui::pos2(center.x - r, y), egui::pos2(center.x + r, y)],
                    egui::Stroke::new(2.0f32, ui.visuals().text_color()),
                );
            }
            let name = match ch {
                Channel::Rgb => t.curve_rgb,
                Channel::Red => t.curve_red,
                Channel::Green => t.curve_green,
                Channel::Blue => t.curve_blue,
            };
            if resp.on_hover_text(name).clicked() {
                picked = Some(ch);
            }
        }
    });
    picked
}

/// The square curve graph over a faint histogram. Click adds a point, drag
/// moves one (or adds one where the drag starts), and double-clicking a
/// point or dragging it off the top or bottom removes it. The two end
/// points move but stay. Returns whether `curve` changed.
fn curve_graph(
    ui: &mut egui::Ui,
    curve: &mut Curve,
    color: egui::Color32,
    bins: Option<&[[f32; 256]; 3]>,
) -> bool {
    let side = ui.available_width();
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click_and_drag());
    let grab = font_size::px(ui.style(), CURVE_GRAB);
    let dot = font_size::px(ui.style(), CURVE_DOT);

    let to_screen = |x: f32, y: f32| {
        egui::pos2(
            rect.left() + x * rect.width(),
            rect.bottom() - y * rect.height(),
        )
    };
    let level = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let to_level = |p: egui::Pos2| {
        (
            level((p.x - rect.left()) / rect.width()),
            level((rect.bottom() - p.y) / rect.height()),
        )
    };
    let point_at = |q: [u8; 2]| to_screen(q[0] as f32 / 255.0, q[1] as f32 / 255.0);
    let nearest = |c: &Curve, p: egui::Pos2| {
        c.points()
            .iter()
            .enumerate()
            .map(|(i, &q)| (i, point_at(q).distance(p)))
            .filter(|&(_, d)| d <= grab)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    };
    let interior = |c: &Curve, i: usize| i > 0 && i + 1 < c.points().len();

    let grab_id = resp.id.with("grabbed");
    let mut grabbed: Option<usize> = ui.data(|d| d.get_temp(grab_id));
    let mut changed = false;
    if resp.drag_started() {
        grabbed = ui.input(|i| i.pointer.press_origin()).and_then(|p| {
            nearest(curve, p).or_else(|| {
                let (x, y) = to_level(p);
                let added = curve.insert(x, y);
                changed |= added.is_some();
                added
            })
        });
    }
    if let (Some(i), true, Some(p)) = (grabbed, resp.dragged(), resp.interact_pointer_pos()) {
        let off = p.y < rect.top() - 2.0 * grab || p.y > rect.bottom() + 2.0 * grab;
        let before = *curve;
        if off && interior(curve, i) {
            curve.remove(i);
            grabbed = None;
        } else {
            let (x, y) = to_level(p);
            curve.move_point(i, x, y);
        }
        changed |= *curve != before;
    }
    if resp.drag_stopped() {
        grabbed = None;
    }
    if let Some(p) = resp.interact_pointer_pos() {
        if resp.double_clicked() {
            if let Some(i) = nearest(curve, p).filter(|&i| interior(curve, i)) {
                curve.remove(i);
                changed = true;
            }
        } else if resp.clicked() && nearest(curve, p).is_none() {
            let (x, y) = to_level(p);
            changed |= curve.insert(x, y).is_some();
        }
    }
    ui.data_mut(|d| match grabbed {
        Some(i) => {
            d.insert_temp(grab_id, i);
        }
        None => d.remove::<usize>(grab_id),
    });

    let hovered = resp.hover_pos().and_then(|p| nearest(curve, p));
    if grabbed.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    let colors = theme::colors(ui.ctx());
    // Wider than the graph, so a point on its edge is not cut in half.
    let painter = ui.painter_at(rect.expand(dot + 1.0));
    painter.rect_filled(rect, 3.0, colors.histogram_bg);
    if let Some(bins) = bins {
        let smoothed = smooth_bins(bins);
        let sum: [f32; 256] = std::array::from_fn(|i| smoothed.iter().map(|c| c[i]).sum());
        let fill = ui.visuals().weak_text_color().gamma_multiply(0.25);
        paint_bins(&painter, rect, &sum, bins_peak(&sum).max(1.0), fill, None);
    }
    let grid = egui::Stroke::new(1.0f32, colors.histogram_border);
    for k in 1..4 {
        let f = k as f32 / 4.0;
        painter.line_segment([to_screen(f, 0.0), to_screen(f, 1.0)], grid);
        painter.line_segment([to_screen(0.0, f), to_screen(1.0, f)], grid);
    }
    painter.rect_stroke(rect, 3.0, grid, egui::StrokeKind::Inside);
    if !curve.is_linear() {
        painter.line_segment([to_screen(0.0, 0.0), to_screen(1.0, 1.0)], grid);
    }

    const STEPS: usize = 128;
    let line: Vec<egui::Pos2> = (0..=STEPS)
        .map(|i| {
            let x = i as f32 / STEPS as f32;
            to_screen(x, curve.eval(x))
        })
        .collect();
    painter.add(egui::Shape::line(line, egui::Stroke::new(2.0f32, color)));
    let active = grabbed.or(hovered);
    for (i, &q) in curve.points().iter().enumerate() {
        let r = if Some(i) == active { dot * 1.4 } else { dot };
        painter.circle_filled(point_at(q), r, color);
    }

    // The active point's input and output, as Lightroom shows them.
    if let Some(&[x, y]) = active.and_then(|i| curve.points().get(i)) {
        let pad = font_size::px(ui.style(), 6.0);
        painter.text(
            rect.left_top() + egui::vec2(pad, pad),
            egui::Align2::LEFT_TOP,
            format!("{x} / {y}"),
            egui::FontId::proportional(font_size::px(ui.style(), 11.0)),
            ui.visuals().text_color(),
        );
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::one_photo_with_radial_mask;

    /// Draws the Masks tab twice (hover reads the prior frame) with no input
    /// and returns the actions the second frame emits.
    fn masks_tab_actions(app: &App) -> Vec<UiAction> {
        let ctx = egui::Context::default();
        theme::apply(&ctx, theme::Theme::Dark);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(360.0, 900.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run_ui(input.clone(), |ui| {
            draw_masks_tab(ui, app, &mut FrameOutput::default());
        });
        let mut out = FrameOutput::default();
        let _ = ctx.run_ui(input, |ui| {
            draw_masks_tab(ui, app, &mut out);
        });
        out.actions
    }

    /// Picking a radial mask whose feather (0.1234567) doesn't survive the
    /// percent round trip in f32 must not push a SetMask without user input,
    /// which would record an undo step and a sidecar write (UI-A-01).
    #[test]
    fn picking_a_radial_mask_pushes_no_edit() {
        let (app, dir, _photo) = one_photo_with_radial_mask("radial-feather", 0.123_456_7);
        let actions = masks_tab_actions(&app);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !actions.iter().any(|a| matches!(a, UiAction::SetMask(..))),
            "picking the mask pushed {actions:?}"
        );
    }
}
