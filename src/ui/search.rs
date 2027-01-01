// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two search fields: the header's looks in the whole catalog, and the
//! one after the folder's name in that folder. Beside the second, what search
//! is doing.

use super::{font_size, form, FrameOutput, UiAction};
use crate::app::{App, SearchScope};
use crate::i18n::t;

const CATALOG_WIDTH: f32 = 260.0;
const FOLDER_WIDTH: f32 = 200.0;

/// The field's text, and what it had searched for when it was last drawn.
#[derive(Clone, Default)]
struct Typed {
    text: String,
    on: Option<String>,
}

/// The header's field, on every screen. A build with no search has none.
pub(super) fn catalog_field(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    if !crate::app::SEARCH_OFFERED {
        return;
    }
    // Room for the clear button, so it never moves the field.
    let room = ui.available_width() - clear_room(ui);
    let width = font_size::px(ui.style(), CATALOG_WIDTH).min(room);
    ui.add_enabled_ui(!app.folder_roots().is_empty(), |ui| {
        if let Some(text) = field(ui, app, SearchScope::Catalog, width) {
            out.actions.push(UiAction::SearchCatalog(text));
        }
    });
    if app.search_text_in(SearchScope::Catalog).is_some() && app.searching() {
        weak(ui, t().searching.into());
    }
}

/// The field after the open folder's name. A search's page has no folder.
pub(super) fn folder_field(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    if app.on_results() {
        return;
    }
    let width = folder_field_width(ui);
    if let Some(text) = field(ui, app, SearchScope::Folder, width) {
        out.actions.push(UiAction::Search(text));
    }
}

/// What [`folder_field`] takes of the title row, for the folder's name to
/// leave free.
pub(super) fn folder_field_room(ui: &egui::Ui, app: &App) -> f32 {
    if !app.search_on() || app.on_results() {
        return 0.0;
    }
    folder_field_width(ui) + clear_room(ui) + ui.spacing().item_spacing.x
}

/// Half the row at most, so a narrow window keeps the rest of it.
fn folder_field_width(ui: &egui::Ui) -> f32 {
    font_size::px(ui.style(), FOLDER_WIDTH).min(ui.max_rect().width() / 2.0)
}

fn clear_room(ui: &egui::Ui) -> f32 {
    font_size::px(ui.style(), 24.0) + ui.spacing().item_spacing.x
}

/// A field `width` wide that returns what to search for in `scope`. Enter
/// searches for what is typed. Esc or the clear button ends the search, which
/// is empty text. The field follows a search that a command starts. Opening a
/// folder empties the folder's field and leaves the header's text.
fn field(ui: &mut egui::Ui, app: &App, scope: SearchScope, width: f32) -> Option<String> {
    let t = t();
    let (name, hint) = match scope {
        SearchScope::Catalog => ("catalog_search", t.search_all_folders),
        SearchScope::Folder => ("folder_search", t.search_this_folder),
    };
    let id = egui::Id::new(name);
    let mut typed: Typed = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let on = app.search_field_text(scope);
    if typed.on.as_deref() != on {
        typed = Typed {
            text: on.unwrap_or_default().to_string(),
            on: on.map(str::to_string),
        };
    }

    let resp = ui
        .add(
            egui::TextEdit::singleline(&mut typed.text)
                .id_salt((name, "text"))
                .hint_text(hint)
                .char_limit(crate::command::MAX_SEARCH_CHARS)
                .desired_width(width),
        )
        .on_hover_text(without_model(app).unwrap_or(t.search_photos_tip));
    let mut clear = false;
    if on.is_some() || !typed.text.is_empty() {
        clear = ui.button("\u{d7}").on_hover_text(t.clear_search).clicked();
    }
    let mut search = None;
    if resp.lost_focus() {
        let (enter, esc) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        clear |= esc;
        // Enter on an emptied field ends the search that was on.
        if enter && (on.is_some() || !typed.text.trim().is_empty()) {
            search = Some(typed.text.clone());
        }
    }
    if clear {
        typed.text.clear();
        search = on.is_some().then(String::new);
    }
    ui.data_mut(|d| d.insert_temp(id, typed));
    search
}

/// The folders a search of the catalog could not look in.
pub(super) fn missing(ui: &mut egui::Ui, app: &App) {
    if !app.on_results() {
        return;
    }
    let months = app.search_unopened_months();
    if months > 0 {
        form::hint(ui, &(t().search_unopened_months)(months));
    }
    if app.search_missing().is_empty() {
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
    } else if app.searching() && !app.on_results() {
        // The header says so for a search of the catalog.
        if app.search_text_in(SearchScope::Folder).is_some() {
            weak(ui, t.searching.into());
        }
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
