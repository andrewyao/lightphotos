use super::*;

use crate::app::{App, GridSort, Region, SHOW_EYES_FILTER};
use crate::navigation::{Cmp, FlagFilter};
use crate::sidecar::ColorLabel;

/// The grid's two rows of controls share these, in points before
/// `font_size::px` scales them: the gap between items, the room inside each
/// button, and the margin around the row.
const ITEM_GAP: f32 = 10.0;
pub(super) const BUTTON_PAD: egui::Vec2 = egui::vec2(8.0, 3.0);
const ROW_MARGIN: egui::Vec2 = egui::vec2(10.0, 6.0);
/// The gear that opens Copy Settings. egui's default fonts carry it.
const COG: &str = "\u{2699}";
/// The slide show's Play arrow.
const PLAY: &str = "\u{25b6}";

/// A panel for one of the grid's rows of controls, on top or at the
/// bottom, laid out with the spacing above. The top row is the tour's filter
/// toolbar stop and the bottom row its actions bar.
pub(super) fn toolbar_row<R>(
    ui: &mut egui::Ui,
    id: &'static str,
    bottom: bool,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let style = ui.style().clone();
    // The bottom row is as tall as the side panels' footer tabs, and
    // centers its content in that height rather than taking a margin.
    let margin_y = if bottom { 0.0 } else { ROW_MARGIN.y };
    let margin = egui::Margin::symmetric(
        font_size::px(&style, ROW_MARGIN.x).round() as i8,
        font_size::px(&style, margin_y).round() as i8,
    );
    let height = super::tabs::footer_height(ui);
    let panel = if bottom {
        egui::Panel::bottom(id).exact_size(height)
    } else {
        egui::Panel::top(id)
    };
    let shown = panel
        .frame(
            egui::Frame::side_top_panel(&style)
                .fill(theme::colors(ui.ctx()).toolbar)
                .inner_margin(margin),
        )
        .show_inside(ui, |ui| {
            toolbar_spacing(ui);
            if !bottom {
                return add(ui);
            }
            // Centered on the whole panel, its separator line included, as
            // the Loupe's info bar is, by the row's height last frame.
            let id = egui::Id::new(id).with("row_h");
            let row_h = ui.ctx().data(|d| d.get_temp::<f32>(id));
            let center = ui.ctx().content_rect().bottom() - height / 2.0;
            let h = row_h.unwrap_or(ui.spacing().interact_size.y);
            ui.add_space((center - h / 2.0 - ui.cursor().top()).max(0.0));
            let row = ui.scope(add);
            let drawn = row.response.rect.height();
            if row_h.is_none_or(|h| (h - drawn).abs() > 0.5) {
                ui.ctx().data_mut(|d| d.insert_temp(id, drawn));
                ui.ctx().request_repaint();
            }
            row.inner
        });
    let step = if bottom {
        tour::TourStep::Actions
    } else {
        tour::TourStep::Filters
    };
    tour::anchor(ui.ctx(), step, shown.response.rect);
    shown.inner
}

/// The toolbar rows' gaps and button padding, for a row drawn elsewhere.
/// One row of `add`, centered in the width available by last frame's
/// width, as the Loupe's bar is. A row wider than the space starts at the
/// left.
fn centered_row<R>(ui: &mut egui::Ui, id: &'static str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let id = egui::Id::new(id);
    let last = ui.ctx().data(|d| d.get_temp::<f32>(id));
    let avail = ui.available_width();
    ui.horizontal(|ui| {
        if let Some(w) = last {
            let gap = ui.spacing().item_spacing.x;
            ui.add_space(((avail - w) / 2.0 - gap).max(0.0));
        }
        // Its own row, so the keyboard cursor's outline skips the lead-in.
        let row = ui.horizontal(add);
        let w = row.response.rect.width();
        if last.is_none_or(|l| (l - w).abs() > 0.5) {
            ui.ctx().data_mut(|d| d.insert_temp(id, w));
            ui.ctx().request_repaint();
        }
        row.inner
    })
    .inner
}

pub(super) fn toolbar_spacing(ui: &mut egui::Ui) {
    let style = ui.style().clone();
    let spacing = ui.spacing_mut();
    spacing.item_spacing.x = font_size::px(&style, ITEM_GAP);
    spacing.button_padding = egui::vec2(
        font_size::px(&style, BUTTON_PAD.x),
        font_size::px(&style, BUTTON_PAD.y),
    );
    // A row centers its items in this height, so it must fit the padded
    // buttons or the labels ride high.
    let text = egui::TextStyle::Button.resolve(&style).size;
    spacing.interact_size.y = spacing
        .interact_size
        .y
        .max(text + 2.0 * spacing.button_padding.y);
}

/// A keyboard-focusable control in the Grid toolbar. `ALL` is the
/// row order: `grid_toolbar` draws the row from it and `App::toolbar_move`
/// walks it, so the F6 cursor's index is a position in
/// [`ToolbarControl::drawn`].
#[derive(Clone, Copy)]
pub(crate) enum ToolbarControl {
    FilterCmp(Cmp),
    Star(u8),
    Unrated,
    Flag(Option<Flag>),
    Label(ColorLabel),
    EyesClosed,
    Sort,
    SortDirection,
}

impl ToolbarControl {
    const ALL: &'static [Self] = &[
        Self::Unrated,
        Self::FilterCmp(Cmp::Gte),
        Self::FilterCmp(Cmp::Eq),
        Self::FilterCmp(Cmp::Lte),
        Self::Star(1),
        Self::Star(2),
        Self::Star(3),
        Self::Star(4),
        Self::Star(5),
        Self::Flag(None),
        Self::Flag(Some(Flag::Pick)),
        Self::Flag(Some(Flag::Reject)),
        Self::Label(ColorLabel::Red),
        Self::Label(ColorLabel::Yellow),
        Self::Label(ColorLabel::Green),
        Self::Label(ColorLabel::Blue),
        Self::Label(ColorLabel::Purple),
        Self::EyesClosed,
        Self::Sort,
        Self::SortDirection,
    ];

    /// How far the F6 cursor walks. Bulk actions are excluded because their
    /// count varies with the selection.
    pub(crate) const DRAWN: usize = {
        let mut n = 0;
        let mut i = 0;
        while i < Self::ALL.len() {
            if Self::ALL[i].is_drawn() {
                n += 1;
            }
            i += 1;
        }
        n
    };

    const fn is_drawn(self) -> bool {
        match self {
            Self::EyesClosed => SHOW_EYES_FILTER,
            _ => true,
        }
    }

    pub(crate) fn drawn() -> impl Iterator<Item = Self> {
        Self::ALL.iter().copied().filter(|c| c.is_drawn())
    }

    /// Controls that open a group in the row get a separator before them.
    /// The unrated icon, the comparators and the stars are one group.
    fn starts_group(self) -> bool {
        matches!(
            self,
            Self::Flag(None) | Self::Label(ColorLabel::Red) | Self::EyesClosed | Self::Sort
        )
    }

    /// What a click on this control, or Enter on it, does.
    pub(crate) fn action(self, app: &App) -> UiAction {
        match self {
            Self::FilterCmp(cmp) => UiAction::SetFilterCmp(cmp),
            // Clicking the star the filter is on clears it, as the toggles do.
            Self::Star(n) => {
                let star = Some((app.filter_cmp(), n));
                UiAction::SetFilter(if app.filter() == star { None } else { star })
            }
            Self::Unrated => {
                let unrated = matches!(app.filter(), Some((Cmp::Eq, 0)));
                UiAction::SetFilter(if unrated { None } else { Some((Cmp::Eq, 0)) })
            }
            // Each flag toggles on its own; a photo with any lit flag shows.
            Self::Flag(f) => UiAction::SetFlagFilter(app.flag_filter().toggled(f)),
            // Each dot toggles on its own; a photo with any lit label shows.
            Self::Label(label) => {
                let mut labels = app.label_filter().to_vec();
                if let Some(i) = labels.iter().position(|&l| l == label) {
                    labels.remove(i);
                } else {
                    labels.push(label);
                }
                UiAction::SetLabelFilter(labels)
            }
            Self::EyesClosed => UiAction::ToggleEyesClosed,
            // The keyboard steps to the next sort; a click opens the dropdown.
            Self::Sort => {
                let sorts = sort_choices(app);
                let at = sorts.iter().position(|&s| s == app.sort_order().key);
                UiAction::SetSort(sorts[at.map_or(0, |i| (i + 1) % sorts.len())])
            }
            Self::SortDirection => UiAction::ReverseSort,
        }
    }

    fn widget(self, ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) -> egui::Response {
        let t = t();
        match self {
            // The comparator applies to the next star click. It stays
            // highlighted even when no filter is set.
            Self::FilterCmp(cmp) => super::flat_toggle(ui, app.filter_cmp() == cmp, cmp_glyph(cmp))
                .on_hover_text(match cmp {
                    Cmp::Gte => t.at_least_n_stars,
                    Cmp::Eq => t.exactly_n_stars,
                    Cmp::Lte => t.at_most_n_stars,
                }),
            Self::Star(n) => {
                // `Eq` lights only star N; `Gte` and `Lte` light stars 1 through N.
                let filled = match app.filter() {
                    Some((cmp, v)) if (1..=5).contains(&v) => {
                        if cmp == Cmp::Eq {
                            n == v
                        } else {
                            n <= v
                        }
                    }
                    _ => false,
                };
                let glyph = if filled { "\u{2605}" } else { "\u{2606}" };
                let color = if filled {
                    theme::colors(ui.ctx()).star
                } else {
                    theme::colors(ui.ctx()).label
                };
                let star = egui::Label::new(egui::RichText::new(glyph).size(20.0).color(color))
                    .sense(egui::Sense::click());
                ui.add(star)
                    .on_hover_text((t.show_rated)(cmp_glyph(app.filter_cmp()), n))
            }
            Self::Flag(f) => {
                if f.is_none() {
                    ui.label(t.flag_filter_label);
                }
                flag_toggle(ui, f, app.flag_filter().contains(f))
                    .on_hover_text((t.show_flagged)(crate::app::flag_name(f)))
            }
            Self::Label(label) => {
                if label == ColorLabel::Red {
                    ui.label(t.label_filter_label);
                }
                let on = app.label_filter().contains(&label);
                label_dot(ui, label, on).on_hover_text((t.show_labeled)(super::label_name(label)))
            }
            Self::Unrated => {
                let on = matches!(app.filter(), Some((Cmp::Eq, 0)));
                unrated_button(ui, on).on_hover_text(t.unrated_tip)
            }
            Self::EyesClosed => super::flat_toggle(ui, app.eyes_filter_on(), t.eyes_closed)
                .on_hover_text(t.eyes_closed_tip),
            Self::Sort => {
                ui.label(t.sort_by);
                let current = app.sort_order().key;
                let name = |sort| match sort {
                    GridSort::Name => t.sort_name,
                    GridSort::Time => t.sort_time,
                    GridSort::Modified => t.sort_modified,
                    GridSort::Size => t.sort_size,
                    GridSort::Shutter => t.sort_shutter,
                    GridSort::Quality => t.sort_quality,
                    GridSort::Rating => t.sort_rating,
                    GridSort::Edited => t.sort_edited,
                    GridSort::Match => t.sort_match,
                };
                egui::ComboBox::from_id_salt("grid_sort")
                    .selected_text(name(current))
                    .width(0.0)
                    .show_ui(ui, |ui| {
                        for sort in sort_choices(app) {
                            let mut item = ui.selectable_label(current == sort, name(sort));
                            let tip = match sort {
                                GridSort::Name => None,
                                GridSort::Time => Some(t.sort_time_tip),
                                GridSort::Modified => Some(t.sort_modified_tip),
                                GridSort::Size => Some(t.sort_size_tip),
                                GridSort::Shutter => Some(t.sort_shutter_tip),
                                GridSort::Quality => Some(t.sort_quality_tip),
                                GridSort::Rating => Some(t.sort_rating_tip),
                                GridSort::Edited => Some(t.sort_edited_tip),
                                GridSort::Match => None,
                            };
                            if let Some(tip) = tip {
                                item = item.on_hover_text(tip);
                            }
                            if item.clicked() && current != sort {
                                out.actions.push(UiAction::SetSort(sort));
                            }
                        }
                    })
                    .response
            }
            Self::SortDirection => {
                let (glyph, tip) = if app.sort_order().descending {
                    ("\u{2193}", t.sort_descending_tip)
                } else {
                    ("\u{2191}", t.sort_ascending_tip)
                };
                // The best match has only one way round.
                ui.add_enabled_ui(app.sort_order().key != GridSort::Match, |ui| {
                    super::flat_toggle(ui, false, glyph).on_hover_text(tip)
                })
                .inner
            }
        }
    }
}

/// The Grid's sorts on offer: the best match on a search's page only. Quality waits out a scoring run, since each
/// new score would reorder the Grid, and the browser can't read a file's
/// metadata by path.
fn sort_choices(app: &App) -> Vec<GridSort> {
    [
        GridSort::Match,
        GridSort::Name,
        GridSort::Time,
        GridSort::Modified,
        GridSort::Edited,
        GridSort::Rating,
        GridSort::Size,
        GridSort::Shutter,
        GridSort::Quality,
    ]
    .into_iter()
    .filter(|&sort| match sort {
        GridSort::Quality => app.quality_sort_available(),
        GridSort::Match => app.on_results(),
        _ => !(cfg!(target_arch = "wasm32") && sort.reads_files()),
    })
    .collect()
}

/// A flag filter toggle: the flag's icon on a button-sized plate that fills
/// with the selection color while the filter shows that flag, as a lit
/// comparator does.
fn flag_toggle(ui: &mut egui::Ui, flag: Option<Flag>, on: bool) -> egui::Response {
    let side = font_size::px(ui.style(), 20.0);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(side * 1.4, side * 1.2), egui::Sense::click());
    let colors = theme::colors(ui.ctx());
    let radius = ui.visuals().widgets.inactive.corner_radius;
    if on {
        ui.painter().rect_filled(rect, radius, colors.selection_bg);
    } else if resp.hovered() {
        let hovered = ui.visuals().widgets.hovered.weak_bg_fill;
        ui.painter().rect_filled(rect, radius, hovered);
    }
    let coverage = if on {
        FlagCoverage::All
    } else {
        FlagCoverage::None
    };
    let mark = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
    super::paint_flag_mark(
        ui,
        mark,
        flag,
        coverage,
        (colors.value, colors.label),
        resp.hovered(),
    );
    resp
}

/// A color label filter toggle: a dot of the label's color, ringed while
/// the filter shows that label.
fn label_dot(ui: &mut egui::Ui, label: ColorLabel, on: bool) -> egui::Response {
    let side = font_size::px(ui.style(), 20.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side * 0.8, side), egui::Sense::click());
    let colors = theme::colors(ui.ctx());
    let painter = ui.painter();
    let r = side * 0.25;
    painter.circle_filled(rect.center(), r, super::label_color(label));
    let ring = if on {
        Some(colors.value)
    } else if resp.hovered() {
        Some(colors.label)
    } else {
        None
    };
    if let Some(ring) = ring {
        painter.circle_stroke(
            rect.center(),
            r + side * 0.1,
            egui::Stroke::new((side * 0.08).max(1.0), ring),
        );
    }
    resp
}

/// The Unrated filter as an icon toggle beside the flag ones: a hollow star
/// struck through, lit while the filter is on.
fn unrated_button(ui: &mut egui::Ui, on: bool) -> egui::Response {
    let side = font_size::px(ui.style(), 20.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    let colors = theme::colors(ui.ctx());
    let color = if on {
        colors.star
    } else if resp.hovered() {
        colors.value
    } else {
        colors.label
    };
    let painter = ui.painter();
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "\u{2606}",
        egui::FontId::proportional(side * 0.9),
        color,
    );
    let r = rect.shrink(side * 0.2);
    painter.line_segment(
        [r.left_bottom(), r.right_top()],
        egui::Stroke::new((side * 0.08).max(1.0), color),
    );
    resp
}

/// The flag states in the order their icons sit: Unflagged, Picked, Rejected.
pub(super) const FLAG_STATES: [Option<Flag>; 3] = [None, Some(Flag::Pick), Some(Flag::Reject)];

/// "Flag:" and a dropdown of the flag filters, for the grid's toolbar and
/// the Compare pane's. `pick` gets a choice other than `current`.
pub(super) fn flag_filter_menu(
    ui: &mut egui::Ui,
    id: &'static str,
    choices: &[FlagFilter],
    current: FlagFilter,
    mut pick: impl FnMut(FlagFilter),
) -> egui::Response {
    let t = t();
    ui.label(t.flag_filter_label);
    let name = |f| match f {
        FlagFilter::Picked => t.flag_picked,
        FlagFilter::Unflagged => t.flag_unflagged,
        FlagFilter::Rejected => t.flag_rejected,
        FlagFilter::NotRejected => t.flag_not_rejected,
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(name(current))
        .width(0.0)
        .show_ui(ui, |ui| {
            for &f in choices {
                if ui.selectable_label(current == f, name(f)).clicked() && current != f {
                    pick(f);
                }
            }
        })
        .response
}

fn cmp_glyph(cmp: Cmp) -> &'static str {
    match cmp {
        Cmp::Gte => "\u{2265}",
        Cmp::Eq => "=",
        Cmp::Lte => "\u{2264}",
    }
}

pub(super) fn grid_toolbar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    toolbar_row(ui, "grid_toolbar", false, |ui| {
        // One row that never wraps; a window too narrow for it scrolls
        // sideways rather than clipping its tail (the sort controls, the
        // count and the Actions menu), as the selection bar does (UI-B-02).
        egui::ScrollArea::horizontal()
            .id_salt("grid_toolbar_scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let t = t();
                    ui.label(t.rating_filter);
                    for (idx, control) in ToolbarControl::drawn().enumerate() {
                        if control.starts_group() {
                            ui.separator();
                        }
                        // A search puts its best match first, whatever the sort.
                        let sorts = matches!(
                            control,
                            ToolbarControl::Sort | ToolbarControl::SortDirection
                        );
                        let resp = if sorts && app.search_ranks().is_some() {
                            ui.add_enabled_ui(false, |ui| control.widget(ui, app, out))
                                .inner
                                .on_disabled_hover_text(t.search_order_tip)
                        } else {
                            control.widget(ui, app, out)
                        };
                        if resp.clicked() && !matches!(control, ToolbarControl::Sort) {
                            out.actions.push(control.action(app));
                        }
                        toolbar_focus_sync(ui, app, idx, &resp, out);
                    }
                    ui.weak((t.n_of_m_photos)(app.shown_photos(), app.total_photos()));
                    all_photos_menu(ui, app, out);

                    if let Some((done, total)) = app.score_progress() {
                        ui.separator();
                        ui.weak((t.scoring_progress)(done, total));
                        if ui.small_button(t.cancel).clicked() {
                            out.actions.push(UiAction::CancelScoring);
                        }
                    }
                    region_focus_marker(ui, app, Region::Toolbar);
                });
            });
    });
}

/// At the Grid title's right end, Play starts a slide show of the photos the
/// Grid shows, and the cog beside it opens the slide show's settings.
pub(super) fn slideshow_buttons(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let any = app.visible_len() > 0;
    let cog = ui
        .add_enabled(any, egui::Button::new(COG))
        .on_hover_text(t.slideshow_menu_tip);
    egui::Popup::menu(&cog)
        .align(egui::RectAlign::BOTTOM_END)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| slideshow_settings(ui, app, out));
    if ui
        .add_enabled(any, egui::Button::new(PLAY))
        .on_hover_text(crate::i18n::keys(t.slideshow_play).as_ref())
        .clicked()
    {
        out.actions.push(UiAction::StartSlideshow);
    }
}

/// The cog's menu: how long each photo shows, whether the order is random,
/// and whether each photo fills the screen.
fn slideshow_settings(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let mut settings = app.slideshow_settings();
    let before = settings;
    egui::Grid::new("slideshow_settings")
        .num_columns(2)
        .spacing([
            font_size::px(ui.style(), ITEM_GAP),
            ui.spacing().item_spacing.y,
        ])
        .show(ui, |ui| {
            ui.label(t.slideshow_duration);
            ui.add(
                egui::Slider::new(&mut settings.secs, crate::app::SlideshowSettings::SECS)
                    .suffix(t.seconds_suffix),
            );
            ui.end_row();
            ui.label(t.slideshow_random);
            ui.checkbox(&mut settings.random, "");
            ui.end_row();
            ui.label(t.slideshow_fill);
            ui.checkbox(&mut settings.fill, "");
            ui.end_row();
        });
    if settings != before {
        out.actions.push(UiAction::SetSlideshowSettings(settings));
    }
}

/// The home page's stand-in for `grid_toolbar`: the same controls, all off,
/// over no photos.
pub(super) fn placeholder_toolbar(ui: &mut egui::Ui, app: &App) {
    // The controls are disabled, so nothing they would ask for can happen.
    let mut ignored = FrameOutput::default();
    toolbar_row(ui, "grid_toolbar", false, |ui| {
        ui.disable();
        ui.horizontal(|ui| {
            let t = t();
            ui.label(t.rating_filter);
            for control in ToolbarControl::drawn() {
                if control.starts_group() {
                    ui.separator();
                }
                control.widget(ui, app, &mut ignored);
            }
            ui.weak((t.n_of_m_photos)(0, 0));
        });
    });
}

/// The home page's stand-in for `selection_bar`: a hint at what goes there.
pub(super) fn placeholder_selection_bar(ui: &mut egui::Ui) {
    toolbar_row(ui, "selection_bar", true, |ui| {
        centered_row(ui, "selection_bar_w", |ui| {
            ui.set_min_height(ui.spacing().interact_size.y);
            ui.weak(t().select_photos_hint);
        });
    });
}

/// Actions in one row under the grid. The grid's own half acts on every
/// photo the filter shows: Score All, Group All Bursts and Auto Adjust All.
/// With one photo selected a second half acts on it; with more, the row
/// acts on the selection alone. Delete sits last behind a divider. The row
/// stays up with nothing selected so the grid doesn't shift when a
/// selection starts.
pub(super) fn selection_bar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let n = app.selection_count();
    toolbar_row(ui, "selection_bar", true, |ui| {
        // One line that never wraps; a window too narrow for it scrolls
        // sideways rather than hiding Export and Delete.
        egui::ScrollArea::horizontal()
            .id_salt("selection_bar_scroll")
            .show(ui, |ui| {
                centered_row(ui, "selection_bar_w", |ui| {
                    // Buttons are taller than a label; keep the row one height.
                    ui.set_min_height(ui.spacing().interact_size.y);
                    // The selection reads as it does under the filmstrip.
                    if n > 0 {
                        strip_bar(ui, app, out);
                    }
                });
            });
    });
}

/// The bar under the filmstrip, over its selection: "Selected photo" or
/// "Selected n photos", the stars, the score, Copy and Apply Adjustment as
/// one pair, and an Actions menu. Across photos rated differently the
/// stars fill solid up to the lowest rating and half-transparent up to the
/// highest, and the score reads as a range.
pub(super) fn strip_bar(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let n = app.selection_count().max(1);
    let colors = theme::colors(ui.ctx());
    ui.strong(if n == 1 {
        t.selected_photo.to_string()
    } else {
        (t.selected_n_photos)(n)
    });

    #[cfg(not(target_arch = "wasm32"))]
    // The Loupe's title row has the button; this row is full there.
    if n == 1
        && app.mode() == ViewMode::Grid
        && app.on_results()
        && ui.button(t.go_to_folder).clicked()
    {
        out.actions.push(UiAction::GoToFolder);
    }

    // One walk of the selection for the stars, the flags and the score.
    let marks = app.selection_summary(n > 1);
    let (lo, hi) = marks.rating_span;
    let star_w = font_size::px(ui.style(), 20.0);
    let star_font = egui::FontId::proportional(font_size::px(ui.style(), 18.0));
    super::markable(ui, app, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for s in 1..=5u8 {
            let (r, resp) =
                ui.allocate_exact_size(egui::vec2(star_w, star_w), egui::Sense::click());
            let (glyph, color) = if s <= lo {
                ("\u{2605}", colors.star)
            } else if s <= hi {
                ("\u{2605}", colors.star.gamma_multiply(0.5))
            } else {
                ("\u{2606}", colors.label)
            };
            ui.painter().text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                glyph,
                star_font.clone(),
                color,
            );
            if resp.clicked() {
                // Clicking the rating every photo already has clears it, as in Lightroom.
                let stars = if lo == s && hi == s { 0 } else { s };
                out.actions.push(UiAction::SetRating(stars));
            }
        }
    });
    let flag_w = font_size::px(ui.style(), 20.0);
    super::markable(ui, app, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for flag in FLAG_STATES {
            let coverage = marks.flag_coverage(flag);
            let resp = super::flag_button(ui, flag, coverage, flag_w, (colors.value, colors.label))
                .on_hover_text((t.set_flag_tip)(crate::app::flag_name(flag)));
            // Marking photos with the state they all have already does nothing.
            if resp.clicked() && coverage != FlagCoverage::All {
                out.actions.push(UiAction::SetFlag(flag));
            }
        }
    });
    if n == 1 {
        if let Some(label) = app.selected_label() {
            let (r, _) =
                ui.allocate_exact_size(egui::vec2(star_w / 2.0, star_w), egui::Sense::hover());
            ui.painter().circle_filled(
                r.center(),
                font_size::px(ui.style(), 5.0),
                super::label_color(label),
            );
        }
    }

    if n == 1 {
        if let Some((score, stale)) = app.shown_score() {
            ui.label(t.score_label);
            ui.label(
                egui::RichText::new(score.value.to_string())
                    .color(super::grid::score_color(&colors, stale)),
            )
            .on_hover_text(super::grid::score_tip(&score, stale));
        }
    } else if let Some((lo, hi, stale)) = marks.score_span {
        ui.label(t.score_label);
        let range = if lo == hi {
            lo.to_string()
        } else {
            format!("{lo}\u{2013}{hi}")
        };
        ui.label(egui::RichText::new(range).color(super::grid::score_color(&colors, stale)));
    }

    adjustment_pair(ui, app, n == 1, out);

    // The bar sits at the window's bottom, so the menu opens upward. In a
    // read-only folder only Export is on.
    let button = ui.button(actions_label(true));
    egui::Popup::menu(&button)
        .align(egui::RectAlign::TOP_START)
        .show(|ui| {
            // Several photos get a heading naming what the menu acts on.
            let score = if n == 1 {
                t.update_score
            } else {
                ui.weak((t.selected_n_photos_title)(n));
                t.update_scores
            };
            super::editable(ui, app, |ui| {
                score_button(ui, app, score, out);
                auto_adjust_button(ui, t.auto_tone, out);
                // One photo has no bursts of its own; the Grid's Actions menu
                // stacks the whole folder.
                if n >= 2
                    && app.group_bursts_available()
                    && ui
                        .button(t.group_all_bursts)
                        .on_hover_text(t.group_selected_bursts_tip)
                        .clicked()
                {
                    out.actions.push(UiAction::GroupSelectedBursts);
                }
            });
            if ui
                .button(t.export_jpg)
                .on_hover_text(crate::i18n::keys(t.export_jpg_tip))
                .clicked()
            {
                out.actions.push(UiAction::ToggleExportForm);
            }
            ui.separator();
            let delete = egui::Button::new(egui::RichText::new(t.delete).color(colors.danger));
            if ui
                .add_enabled(app.delete_available() && !app.read_only(), delete)
                .on_hover_text(delete_tip(app))
                .clicked()
            {
                out.actions.push(UiAction::RequestBulk(BulkKind::Delete));
            }
        });
}

/// What Delete does with the photos here.
fn delete_tip(app: &App) -> &'static str {
    match app.deletes_from_photos() {
        true => t().photos_delete_tip,
        false => t().delete_selection_tip,
    }
}

/// Copy Adjustment, a cog that opens Copy Settings, and Apply Adjustment as
/// one control in three segments. Copy takes one photo's adjustment, so it
/// and the cog wait for a single selection.
fn adjustment_pair(ui: &mut egui::Ui, app: &App, one: bool, out: &mut FrameOutput) {
    let t = t();
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        let r = ui.visuals().widgets.inactive.corner_radius;
        let left = egui::CornerRadius { ne: 0, se: 0, ..r };
        let right = egui::CornerRadius { nw: 0, sw: 0, ..r };
        if ui
            .add_enabled(one, egui::Button::new(t.copy_settings).corner_radius(left))
            .on_hover_text(t.copy_settings_tip)
            .clicked()
        {
            out.actions.push(UiAction::QuickCopySettings);
        }
        if ui
            .add_enabled(one, egui::Button::new(COG).corner_radius(0))
            .on_hover_text(crate::i18n::keys(t.copy_settings_choose_tip))
            .clicked()
        {
            out.actions.push(UiAction::CopySettings);
        }
        let apply = egui::Button::new(t.apply_settings).corner_radius(right);
        let tip = crate::i18n::keys(t.apply_settings_tip);
        let hover = match app.copied_settings_name() {
            Some(name) => [tip.as_ref(), &(t.settings_from)(&name)].join("\n"),
            None => tip.into_owned(),
        };
        let apply = ui
            .add_enabled(app.has_copied_settings() && !app.read_only(), apply)
            .on_disabled_hover_text(t.apply_settings_needs_copy)
            .on_hover_text(hover);
        if apply.clicked() {
            out.actions
                .push(UiAction::RequestBulk(BulkKind::ApplySettings));
        }
    });
}

/// The Actions menu on every photo the Grid shows, after their count.
fn all_photos_menu(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let any = app.visible_len() > 0;
    // The GPX entries reach into subfolders, so an empty folder can be the
    // parent of the photos they act on.
    let gpx = cfg!(not(target_arch = "wasm32")) && app.has_playlist();
    let button = ui.add_enabled(any || gpx, egui::Button::new(actions_label(false)));
    egui::Popup::menu(&button).show(|ui| {
        // The index is in the catalog, so a read-only folder can be indexed.
        #[cfg(not(target_arch = "wasm32"))]
        if app.search_on() {
            let index = ui
                .add_enabled(any, egui::Button::new(t.index_all))
                .on_hover_text(t.index_all_tip);
            if index.clicked() {
                out.actions.push(UiAction::IndexAll);
            }
        }
        // Every other entry edits, so a read-only folder turns them off.
        ui.add_enabled_ui(!app.read_only(), |ui| {
            ui.add_enabled_ui(any, |ui| {
                if app.scoring_available()
                    && ui
                        .button(t.score_all)
                        .on_hover_text(t.score_all_tip)
                        .clicked()
                {
                    out.actions.push(UiAction::ScoreAll);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .add_enabled(
                        app.group_bursts_available(),
                        egui::Button::new(t.group_all_bursts),
                    )
                    .on_hover_text(t.group_all_bursts_tip)
                    .clicked()
                {
                    out.actions.push(UiAction::GroupAllBursts);
                }
                if ui
                    .button(t.auto_adjust_all)
                    .on_hover_text(t.auto_adjust_all_tip)
                    .clicked()
                {
                    out.actions
                        .push(UiAction::RequestBulk(BulkKind::AutoToneAll));
                }
            });
            #[cfg(not(target_arch = "wasm32"))]
            {
                ui.separator();
                if ui
                    .add_enabled(
                        !app.geotag_running(),
                        egui::Button::new(t.import_gps_tracks),
                    )
                    .on_hover_text(t.import_gps_tracks_tip)
                    .clicked()
                {
                    out.actions.push(UiAction::ImportGpsTracks);
                }
                if ui
                    .add_enabled(
                        !app.geotag_running(),
                        egui::Button::new(t.clear_gpx_locations),
                    )
                    .on_hover_text(t.clear_gpx_locations_tip)
                    .clicked()
                {
                    out.actions.push(UiAction::ClearGeotags);
                }
            }
        });
    });
}

/// "Actions" with an arrow for which way its menu opens.
fn actions_label(up: bool) -> String {
    let arrow = if up { "\u{23f6}" } else { "\u{23f7}" };
    format!("{} {arrow}", t().actions_menu)
}

/// "Selected n photos", Rate and an Actions menu over the Compare pane's
/// picks, which the pane's toolbar has no room to lay out as buttons.
pub(super) fn pick_actions(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let picks = app.group_picks().len();
    if picks == 0 {
        return;
    }
    let label = if picks == 1 {
        t.selected_photo.to_string()
    } else {
        (t.selected_n_photos)(picks)
    };
    // The toolbar wraps, but never inside the label.
    ui.add(egui::Label::new(egui::RichText::new(label).strong()).extend());
    super::markable(ui, app, |ui| rate_menu(ui, out));
    // The toolbar sits at the window's bottom, so the menu opens upward.
    let button = ui.button(actions_label(true));
    egui::Popup::menu(&button)
        .align(egui::RectAlign::TOP_START)
        .show(|ui| {
            super::editable(ui, app, |ui| {
                let (score, auto) = if picks == 1 {
                    (t.update_score, t.auto_tone)
                } else {
                    (t.score_all, t.auto_adjust_all)
                };
                score_button(ui, app, score, out);
                auto_adjust_button(ui, auto, out);
            });
            if picks == 1 {
                copy_button(ui, out);
            }
            super::editable(ui, app, |ui| apply_adjustment(ui, app, out));
            export_button(ui, out);
            ui.separator();
            let delete = egui::Button::new(
                egui::RichText::new(t.delete).color(theme::colors(ui.ctx()).danger),
            );
            if ui
                .add_enabled(app.delete_available() && !app.read_only(), delete)
                .on_hover_text(delete_tip(app))
                .clicked()
            {
                out.actions.push(UiAction::RequestDeletePicks);
            }
        });
}

/// Copy Adjustment, then Copy Adjustment… to open Copy Settings, as
/// entries of the Actions menu.
fn copy_button(ui: &mut egui::Ui, out: &mut FrameOutput) {
    let t = t();
    if ui
        .button(t.copy_settings)
        .on_hover_text(t.copy_settings_tip)
        .clicked()
    {
        out.actions.push(UiAction::QuickCopySettings);
    }
    if ui
        .button(t.menu.copy_settings)
        .on_hover_text(crate::i18n::keys(t.copy_settings_choose_tip))
        .clicked()
    {
        out.actions.push(UiAction::CopySettings);
    }
}

fn rate_menu(ui: &mut egui::Ui, out: &mut FrameOutput) {
    let t = t();
    // Only as wide as its label, so it fits the Compare pane's toolbar.
    egui::ComboBox::from_id_salt("bulk_star")
        .selected_text(t.rate_menu)
        .width(0.0)
        .show_ui(ui, |ui| {
            for s in (1u8..=5).rev() {
                if ui.button(star_string(s)).clicked() {
                    out.actions.push(UiAction::SetRating(s));
                }
            }
            if ui.button(t.clear_rating).clicked() {
                out.actions.push(UiAction::SetRating(0));
            }
        });
}

fn score_button(ui: &mut egui::Ui, app: &App, label: &str, out: &mut FrameOutput) {
    if app.scoring_available()
        && ui
            .button(label)
            .on_hover_text(crate::i18n::keys(t().score_selection_tip))
            .clicked()
    {
        out.actions.push(UiAction::ScoreSelection);
    }
}

fn auto_adjust_button(ui: &mut egui::Ui, label: &str, out: &mut FrameOutput) {
    let t = t();
    if ui
        .button(label)
        .on_hover_text(crate::i18n::keys(t.auto_tone_selection_tip))
        .clicked()
    {
        out.actions.push(UiAction::RequestBulk(BulkKind::AutoTone));
    }
}

/// Apply Adjustment, live once one is copied, with where it came from.
fn apply_adjustment(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let apply = ui
        .add_enabled(
            app.has_copied_settings(),
            egui::Button::new(t.apply_settings),
        )
        .on_disabled_hover_text(t.apply_settings_needs_copy)
        .on_hover_text(crate::i18n::keys(t.apply_settings_tip));
    if apply.clicked() {
        out.actions
            .push(UiAction::RequestBulk(BulkKind::ApplySettings));
    }
    if let Some(name) = app.copied_settings_name() {
        ui.weak((t.settings_from)(&name));
    }
}

fn export_button(ui: &mut egui::Ui, out: &mut FrameOutput) {
    let t = t();
    if ui
        .button(t.export_jpg)
        .on_hover_text(crate::i18n::keys(t.export_jpg_tip))
        .clicked()
    {
        out.actions.push(UiAction::ToggleExportForm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rects the keyboard cursor outlines in one headless toolbar frame.
    fn cursor_rects(app: &App) -> Vec<egui::Rect> {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 400.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            grid_toolbar(ui, app, &mut FrameOutput::default());
        });
        output
            .shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                egui::Shape::Rect(shape)
                    if shape.stroke.color == theme::palette(theme::Theme::Dark).cursor =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .collect()
    }

    /// Each control's keyboard cursor rect, with the pointer resting at
    /// `hover` throughout.
    fn control_rects(hover: Option<egui::Pos2>) -> Vec<egui::Rect> {
        let ctx = egui::Context::default();
        theme::apply(&ctx, theme::Theme::Dark);
        let mut app = App::new(None);
        let frame = |app: &App| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 400.0),
                )),
                events: hover.map(egui::Event::PointerMoved).into_iter().collect(),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                grid_toolbar(ui, app, &mut FrameOutput::default());
            })
        };
        // Hover reads last frame's response, so let the pointer settle.
        for _ in 0..3 {
            frame(&app);
        }

        let mut rects = Vec::new();
        for idx in 0..App::TOOLBAR_CONTROLS {
            app.focus_toolbar_control(idx);
            frame(&app);
            rects.extend(frame(&app).shapes.into_iter().filter_map(
                |clipped| match clipped.shape {
                    egui::Shape::Rect(shape)
                        if shape.stroke.color == theme::palette(theme::Theme::Dark).cursor =>
                    {
                        Some(shape.rect)
                    }
                    _ => None,
                },
            ));
        }
        rects
    }

    #[test]
    fn hovering_a_button_does_not_move_the_toolbar() {
        let rest = control_rects(None);
        assert_eq!(rest.len(), App::TOOLBAR_CONTROLS);
        // The Lte comparator isn't selected, and the sort direction never is.
        for idx in [3, App::TOOLBAR_CONTROLS - 1] {
            let hovered = control_rects(Some(rest[idx].center()));
            assert_eq!(hovered, rest, "hovering control {idx} moved the row");
        }
    }

    #[test]
    fn the_focus_cycle_reaches_every_control_the_toolbar_draws() {
        let mut app = App::new(None);
        let mut prev_left = f32::NEG_INFINITY;
        for idx in 0..App::TOOLBAR_CONTROLS {
            app.focus_toolbar_control(idx);
            let rects = cursor_rects(&app);
            assert_eq!(rects.len(), 1, "cursor {idx} outlines one control");
            assert!(
                rects[0].left() > prev_left,
                "cursor {idx} follows the row left to right"
            );
            prev_left = rects[0].left();
        }
        app.focus_toolbar_control(App::TOOLBAR_CONTROLS);
        assert!(
            cursor_rects(&app).is_empty(),
            "a cursor past the last control outlines nothing"
        );
    }

    /// The toolbar filter and the right-click Color Label menu must offer the
    /// same labels. The menu iterates `ColorLabel::ALL` directly, so the only
    /// way they can drift is the filter row; this holds it to `ALL`. Purple
    /// was once filterable but not settable (finding UI-B-01).
    #[test]
    fn the_label_filter_lists_every_settable_label() {
        let filter: Vec<ColorLabel> = ToolbarControl::ALL
            .iter()
            .filter_map(|c| match c {
                ToolbarControl::Label(label) => Some(*label),
                _ => None,
            })
            .collect();
        assert_eq!(filter, ColorLabel::ALL.to_vec());
    }
}
