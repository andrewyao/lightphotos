// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Grid title row's search field, the switch for where it looks, and
//! beside them what search is doing. They sit in a right-to-left row, so the
//! first widget added is rightmost.

use super::{font_size, form, FrameOutput, UiAction};
use crate::app::{App, SearchScope};
use crate::i18n::t;

const FIELD_WIDTH: f32 = 220.0;

/// The field's text, and the search that was on when it was last drawn.
#[derive(Clone, Default)]
struct Typed {
    text: String,
    on: Option<String>,
}

/// Enter searches for what is typed. Esc or the clear button ends the search:
/// the whole folder shows again, or the search's page closes. The field follows a search a command starts or a folder change ends.
pub(super) fn field(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let id = egui::Id::new("photo_search");
    let mut typed: Typed = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let on = app.search_text();
    if typed.on.as_deref() != on {
        typed = Typed {
            text: on.unwrap_or_default().to_string(),
            on: on.map(str::to_string),
        };
    }

    let mut clear = false;
    if on.is_some() || !typed.text.is_empty() {
        clear = ui.button("\u{d7}").on_hover_text(t.clear_search).clicked();
    }
    // Half the row at most, so a narrow window keeps the rest of it.
    let width = font_size::px(ui.style(), FIELD_WIDTH).min(ui.available_width() / 2.0);
    let resp = ui
        .add(
            egui::TextEdit::singleline(&mut typed.text)
                .id_salt("photo_search_field")
                .hint_text(t.search_photos)
                .char_limit(crate::command::MAX_SEARCH_CHARS)
                .desired_width(width),
        )
        .on_hover_text(without_model(app).unwrap_or(t.search_photos_tip));
    if resp.lost_focus() {
        let (enter, esc) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        clear |= esc;
        if enter {
            out.actions.push(UiAction::Search(typed.text.clone()));
        }
    }
    if clear {
        typed.text.clear();
        if on.is_some() {
            out.actions.push(UiAction::Search(String::new()));
        }
    }
    ui.data_mut(|d| d.insert_temp(id, typed));
    scope(ui, app, out);
}

/// Whether the field looks in the whole catalog or only the open folder.
/// Without a folder there is nothing to choose.
fn scope(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    if !app.has_folder_behind() {
        return;
    }
    let t = t();
    let name = |scope| match scope {
        SearchScope::Catalog => t.search_all_folders,
        SearchScope::Folder => t.search_this_folder,
    };
    let now = app.search_scope();
    egui::ComboBox::from_id_salt("search_scope")
        .selected_text(name(now))
        .width(0.0)
        .show_ui(ui, |ui| {
            for scope in [SearchScope::Catalog, SearchScope::Folder] {
                if ui.selectable_label(now == scope, name(scope)).clicked() && now != scope {
                    out.actions.push(UiAction::SetSearchScope(scope));
                }
            }
        });
}

/// The folders a search of the catalog could not look in.
pub(super) fn missing(ui: &mut egui::Ui, app: &App) {
    if !app.on_results() || app.search_missing().is_empty() {
        return;
    }
    let names: Vec<String> = app
        .search_missing()
        .iter()
        .map(|dir| dir.file_name().unwrap_or(dir.as_os_str()))
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    form::hint(ui, &(t().search_missing)(&names.join(", ")));
}

/// The model download, the indexing run or the search under way, or how many
/// of the folder's photos the search shown could not look at. A search with no
/// model has a button to get it.
pub(super) fn status(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let running = match app.search_model_progress() {
        Some((done, total)) => Some((t.downloading_search_model)(
            done / 1_000_000,
            total / 1_000_000,
        )),
        None => app
            .index_progress()
            .map(|(done, total)| (t.indexing_progress)(done, total)),
    };
    if let Some(line) = running {
        if ui.small_button(t.cancel).clicked() {
            out.actions.push(UiAction::CancelIndexing);
        }
        weak(ui, line);
    } else if app.searching() {
        weak(ui, t.searching.into());
    } else {
        if app.search_text().is_some() {
            get_model(ui, app, out);
        }
        unindexed(ui, app, out);
    }
}

/// What Search finds while its model is not downloaded. `None` once it is.
pub(super) fn without_model(app: &App) -> Option<&'static str> {
    let t = t();
    (!app.has_search_model()).then_some(if crate::jobs::index::LABELS_OFFERED {
        t.search_words_only
    } else {
        t.search_names_only
    })
}

/// A button that asks to download the model, while it is missing. The hover
/// text says what Search finds without it.
pub(super) fn get_model(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    if app.search_model_progress().is_some() {
        return;
    }
    if let Some(why) = without_model(app) {
        let button = ui.small_button(t().get_search_model);
        if button.on_hover_text(why).clicked() {
            out.actions.push(UiAction::GetSearchModel);
        }
    }
}

/// "n photos not indexed" and a button to index them, when there are any. No
/// button for a whole catalog's: that is for automatic indexing, which knows
/// which photos it would have to download.
fn unindexed(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let n = app.search_unindexed().len();
    if n == 0 {
        return;
    }
    if !app.on_results() && ui.small_button(t().index_unindexed).clicked() {
        out.actions.push(UiAction::IndexUnindexed);
    }
    weak(ui, (t().n_not_indexed)(n));
}

fn weak(ui: &mut egui::Ui, text: String) {
    ui.add(egui::Label::new(egui::RichText::new(text).weak()).truncate());
}
