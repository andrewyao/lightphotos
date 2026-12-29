use super::*;

use winit::keyboard::KeyCode;

use crate::command::{
    Command, FlagChange, FlagParams, LabelParams, MonochromeParams, Photos, PhotosParams,
    RateParams, RotateParams, SelectParams, SelectWord, Selection, Stars, View, ViewParams, Zoom,
    ZoomParams,
};
use crate::ui;

impl App {
    /// Whether an arrow or Tab key that egui marked "consumed" should still reach
    /// app navigation. egui keeps focus on a slider after a drag and consumes
    /// every later arrow key, and egui_winit consumes every Tab press. We ignore
    /// that unless a slider is being dragged right now, a crop is in progress,
    /// or a text field holds focus, where Left has to move the caret rather
    /// than also stepping to the previous photo. `text_edit_focused` rather
    /// than `egui_wants_keyboard_input`, which is true of any focused widget
    /// and so would strand the arrows this whole method exists to let through.
    pub(crate) fn nav_key_should_fall_through(&self) -> bool {
        !self.cropping()
            && !self.egui_ctx.egui_is_using_pointer()
            && !self.egui_ctx.text_edit_focused()
    }

    /// Handle a key press per the Lightroom key-binding table. A read-only
    /// folder turns away every key that edits ([`key_edits_folder`]).
    pub(crate) fn handle_key(&mut self, code: KeyCode) {
        let shift = self.modifiers.shift_key();
        // Either modifier works as the accelerator everywhere. Only Cmd is
        // idiomatic on a Mac and only Ctrl on Windows and Linux, but a browser
        // window can be either, so both are accepted and no binding here means
        // anything different under one of them. macOS also reads Ctrl+A/E/K as
        // emacs caret motions, but those only apply inside a text field, and
        // egui consumes every key while one has focus, so `main.rs` returns
        // before this runs.
        let cmd = self.modifiers.super_key() || self.modifiers.control_key();
        let alt = self.modifiers.alt_key();

        // Alt+= and Alt+- size all text, in any mode. Shift is allowed so `+` works.
        if alt && !cmd {
            let steps = match code {
                KeyCode::Equal | KeyCode::NumpadAdd => 1,
                KeyCode::Minus | KeyCode::NumpadSubtract => -1,
                _ => 0,
            };
            if steps != 0 {
                ui::font_size::step(&self.egui_ctx, steps);
                self.request_redraw();
                return;
            }
        }

        // The tour dims the whole window, so it owns the keyboard: arrows and
        // Enter step through it, Esc skips it, and every other key waits so a
        // digit can't rate a photo behind it.
        if self.tour_step().is_some() {
            match code {
                KeyCode::Escape => self.end_tour(),
                KeyCode::ArrowRight | KeyCode::Enter | KeyCode::NumpadEnter => self.tour_next(),
                KeyCode::ArrowLeft => self.tour_back(),
                _ => {}
            }
            return;
        }

        // A confirm dialog sits over every tool, so it owns the keyboard ahead
        // of them. Handling Esc here clears the dialog before its next frame,
        // so the modal's own Esc check never runs and nothing cancels twice.
        if self.confirm_open() {
            match code {
                KeyCode::Escape => self.cancel_pending(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.confirm_pending(),
                KeyCode::Tab => self.step_group_delete_focus(shift),
                _ => {}
            }
            return;
        }

        // Copy Settings sits over every tool too: Enter copies, Escape
        // closes, and every other key waits.
        if self.copy_dialog.is_some() {
            match code {
                KeyCode::Escape => self.cancel_copy_settings(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_copy_settings(),
                _ => {}
            }
            return;
        }

        // A read-only folder takes no edit from the keyboard or the menu
        // keys, and says why. Ahead of the tools'
        // own keys, so Delete can't remove a selected mask either.
        let marks = key_marks(code, cmd, alt);
        if key_edits_folder(code, cmd, shift, alt, self.mode == ViewMode::Loupe)
            && !self.takes(marks)
        {
            self.refuse_edit(marks);
            return;
        }

        // While cropping, other keys do nothing, so a stray arrow or digit
        // can't move the selection out from under the crop.
        if self.straighten_tool() != StraightenTool::Off {
            match code {
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_crop(),
                KeyCode::Escape => self.toggle_straighten_tool(),
                _ => {}
            }
            return;
        }
        if self.cropping() {
            match code {
                KeyCode::KeyR if !cmd && !alt => self.commit_crop(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_crop(),
                KeyCode::Escape => self.cancel_crop(),
                KeyCode::BracketLeft if cmd && !alt => self.run_ui(rotate(false)),
                KeyCode::BracketRight if cmd && !alt => self.run_ui(rotate(true)),
                _ => {}
            }
            return;
        }

        // While the WB picker is armed, only Escape (cancel) does anything.
        if self.tool == LoupeTool::WbPicker {
            if code == KeyCode::Escape {
                self.tool = LoupeTool::None;
                self.request_redraw();
            }
            return;
        }

        // K, M and R pick their own tool from Touch Up, as they do from
        // Lightroom's Healing, so they go on to the keys below.
        let picks_tool = matches!(code, KeyCode::KeyK | KeyCode::KeyM | KeyCode::KeyR);
        if self.tool == LoupeTool::TouchUp && !(picks_tool && !cmd && !alt) {
            match code {
                // Esc first stops a generation, then drops its kept stroke,
                // and only then leaves the tool.
                #[cfg(not(target_arch = "wasm32"))]
                KeyCode::Escape if self.generative_holds_esc() => self.cancel_generation(),
                #[cfg(not(target_arch = "wasm32"))]
                KeyCode::Enter | KeyCode::NumpadEnter => self.generate(),
                #[cfg(not(target_arch = "wasm32"))]
                KeyCode::Delete | KeyCode::Backspace if self.fill_picked() => {
                    self.delete_picked_fill()
                }
                KeyCode::Escape => {
                    self.tool = LoupeTool::None;
                    self.touchup_selected = None;
                    self.request_redraw();
                }
                KeyCode::Delete | KeyCode::Backspace => self.delete_selected_touchup(),
                KeyCode::KeyZ if cmd && !shift => self.undo_touchup(),
                // Brackets size the brush here instead of rotating.
                KeyCode::BracketLeft | KeyCode::BracketRight if !cmd && !alt => {
                    let up = code == KeyCode::BracketRight;
                    if shift {
                        self.step_touchup_feather(if up { 0.1 } else { -0.1 });
                    } else {
                        self.step_touchup_radius(up);
                    }
                }
                KeyCode::KeyQ if !cmd && !alt => self.toggle_touchup(),
                KeyCode::KeyO if !cmd && !alt && shift => self.select_next_touchup(),
                KeyCode::KeyO if !cmd && !alt => self.toggle_touchup_spots(),
                _ => {}
            }
            return;
        }

        // Esc lets go of the selected mask, then puts a gradient tool down,
        // which leaves the Brush, then leaves the Masks page. Delete removes
        // the selected mask rather than the photo. With the Brush armed, the
        // brackets size and feather it, as they do Touch Up's.
        let mask_selected = self.selected_mask().filter(|_| self.masks_shown());
        if self.mask_tool().is_some() || mask_selected.is_some() {
            match code {
                KeyCode::BracketLeft | KeyCode::BracketRight
                    if self.brush_armed() && !cmd && !alt =>
                {
                    let up = code == KeyCode::BracketRight;
                    if shift {
                        self.step_brush_feather(if up { 0.1 } else { -0.1 });
                    } else {
                        self.step_brush_radius(up);
                    }
                    return;
                }
                KeyCode::Escape if mask_selected.is_some() => {
                    self.mask_selected = None;
                    self.request_redraw();
                    return;
                }
                KeyCode::Escape => {
                    // From the Brush, Esc leaves the Masks page for the
                    // sliders, as Lightroom's closes Masking.
                    if self.brush_armed() && self.on_masks_page() {
                        self.set_develop_tab(DevelopTab::Sliders);
                    }
                    self.tool = LoupeTool::None;
                    self.request_redraw();
                    return;
                }
                KeyCode::Delete | KeyCode::Backspace if !cmd => {
                    if let Some(i) = mask_selected {
                        self.delete_mask(i);
                    }
                    return;
                }
                _ => {}
            }
        }

        // While the name prompt is open, only Escape and Enter act. egui
        // swallows keys while the field holds focus, so this is the fallback
        // for a prompt that lost focus, where `x` would export and a digit
        // would re-rate.
        if self.preset_name_edit.is_some() {
            match code {
                KeyCode::Escape => self.cancel_preset_name(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_preset_name(),
                _ => {}
            }
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if self.catalog_prompt_open() {
            match code {
                KeyCode::Escape => self.cancel_catalog_name(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_catalog_name(),
                _ => {}
            }
            return;
        }

        // The GPS import dialog is a modal (like Copy Settings), so it owns
        // the keyboard: Esc cancels, Enter commits once a track is found, and
        // every other key waits instead of acting on the photos behind it.
        #[cfg(not(target_arch = "wasm32"))]
        if self.import_dialog_open() {
            match code {
                KeyCode::Escape => self.cancel_import_dialog(),
                KeyCode::Enter | KeyCode::NumpadEnter => self.commit_import_dialog(),
                _ => {}
            }
            return;
        }

        // This can come up unasked, so a key meant for the photos must not
        // answer yes: only Esc acts, as Not Now.
        #[cfg(not(target_arch = "wasm32"))]
        if self.search_question_open() {
            if code == KeyCode::Escape {
                self.answer_search_question(false);
            }
            return;
        }

        // While the export form is open, Enter runs it and Escape closes it.
        // Other keys still act, so the selection can change under the form.
        if self.export_form_open() {
            match code {
                KeyCode::Escape => return self.close_export_form(),
                KeyCode::Enter | KeyCode::NumpadEnter => return self.run_export_form(),
                _ => {}
            }
        }

        // Cmd+, toggles Settings. While it is open, Esc closes it and every
        // other key waits, so a digit can't re-rate the photo behind it.
        if cmd && code == KeyCode::Comma {
            self.show_settings = !self.show_settings;
            self.request_redraw();
            return;
        }
        if self.show_settings {
            if code == KeyCode::Escape {
                self.show_settings = false;
                self.request_redraw();
            }
            return;
        }

        // `?` (Shift+/) toggles the shortcut help.
        if shift && code == KeyCode::Slash {
            self.show_help = !self.show_help;
            self.request_redraw();
            return;
        }
        if self.show_help && code == KeyCode::Escape {
            self.show_help = false;
            self.request_redraw();
            return;
        }

        // Past the dialogs shown over the view, Esc leaves it before focus
        // can take the key.
        if code == KeyCode::Escape && self.fullscreen_shown() {
            self.exit_fullscreen(super::fullscreen::Leave::App);
            return;
        }

        // As in Lightroom: 0-5 rate (0 clears), and Shift+0-5 rates and moves
        // on to the next photo. 6-9 toggle the red, yellow, green and blue
        // labels.
        if !cmd && !alt {
            if let Some(n) = digit_of(code) {
                if let Ok(stars) = Stars::try_from(n) {
                    self.run_ui(Command::Rate(RateParams {
                        stars,
                        advance: shift,
                        photos: Photos::Selected,
                    }));
                    return;
                }
                if let Some(label) = crate::sidecar::ColorLabel::from_digit(n).filter(|_| !shift) {
                    self.run_ui(Command::Label(LabelParams {
                        label,
                        on: None,
                        photos: Photos::Selected,
                    }));
                    return;
                }
            }
        }

        let loupe = self.mode == ViewMode::Loupe;
        match code {
            // Shift is allowed so `+` works on a US layout.
            KeyCode::Equal | KeyCode::NumpadAdd if cmd && loupe => self.run_ui(zoom(Zoom::In)),
            KeyCode::Minus | KeyCode::NumpadSubtract if cmd && loupe => {
                self.run_ui(zoom(Zoom::Out))
            }
            KeyCode::BracketLeft if cmd && !alt && loupe => self.run_ui(rotate(false)),
            KeyCode::BracketRight if cmd && !alt && loupe => self.run_ui(rotate(true)),
            // `main.rs` sends Space only on a tap, not while it's held to pan.
            KeyCode::Space if loupe => self.run_ui(zoom(Zoom::Cycle)),
            KeyCode::KeyZ if loupe && !cmd && !alt => self.run_ui(zoom(Zoom::Cycle)),
            KeyCode::Space if self.focus == Region::Grid => self.nav_enter(),

            // F6 cycles between the main region and the Toolbar and Filmstrip.
            // Inside an entered region it moves between that region's controls.
            KeyCode::F6 => match self.focus_level {
                FocusLevel::Selected => self.cycle_region(shift),
                FocusLevel::Entered => self.cycle_control(shift),
            },
            // Tab and Shift+Tab move between items inside the focused region.
            // F6 moves between regions.
            KeyCode::Tab if self.focus == Region::Folders => {
                self.focus_level = FocusLevel::Entered;
                self.folder_move(if shift { -1 } else { 1 });
            }
            KeyCode::Tab if self.focus == Region::Grid && self.mode == ViewMode::Grid => {
                self.focus_level = FocusLevel::Entered;
                self.move_grid(if shift { -1 } else { 1 }, 0);
            }
            KeyCode::Tab if self.focus == Region::Toolbar => {
                self.focus_level = FocusLevel::Entered;
                self.toolbar_move(if shift { -1 } else { 1 });
            }
            KeyCode::Tab if self.focus == Region::Develop => {
                self.focus_level = FocusLevel::Entered;
                self.develop_move(if shift { -1 } else { 1 });
            }
            KeyCode::Tab if self.focus == Region::Filmstrip => {
                self.focus_level = FocusLevel::Entered;
                self.step_loupe(!shift);
            }

            KeyCode::KeyO if cmd && !alt => self.open_folder_picker(),
            KeyCode::KeyO if loupe && !cmd && !alt => self.selection_key(shift),
            // Lightroom's K: the Brush, on the Masks page.
            KeyCode::KeyK if !cmd && !alt => self.toggle_mask_tool(super::masks::MaskKind::Brush),
            KeyCode::KeyQ if loupe && !cmd && !alt => {
                self.reveal_develop();
                self.set_develop_tab(DevelopTab::Masks);
                self.toggle_touchup();
            }
            // Lightroom's keys: M draws a Linear Gradient, Shift+M a Radial.
            KeyCode::KeyM if !cmd && !alt => self.toggle_mask_tool(if shift {
                super::masks::MaskKind::Radial
            } else {
                super::masks::MaskKind::Linear
            }),

            KeyCode::KeyG if cmd && shift && !alt => self.ungroup_selected(),
            KeyCode::KeyG if cmd && !alt => self.group_selected(),
            KeyCode::KeyG if !cmd && !alt => self.run_ui(view(View::Grid)),
            KeyCode::KeyI if !cmd && !alt => self.click_rail(RailItem::Info),
            KeyCode::KeyE if cmd && shift && !alt => self.toggle_export_form(),
            KeyCode::KeyE if !cmd && !alt && self.mode == ViewMode::Grid => {
                self.run_ui(view(View::Loupe))
            }
            KeyCode::KeyD if cmd && !alt => self.run_ui(select(SelectWord::None)),
            KeyCode::KeyD if !alt => self.run_ui(view(View::Develop)),
            KeyCode::KeyR if !cmd && !alt => self.enter_crop(),
            KeyCode::KeyC if !cmd && !alt => self.compare_stack(),
            KeyCode::KeyP if !cmd && !alt => self.run_ui(flag(FlagChange::Pick)),
            KeyCode::KeyX if !cmd && !alt => self.run_ui(flag(FlagChange::Reject)),
            KeyCode::KeyU if !cmd && !alt => self.run_ui(flag(FlagChange::None)),
            KeyCode::Backquote if !cmd && !alt => self.run_ui(flag(FlagChange::TogglePick)),
            KeyCode::Enter | KeyCode::NumpadEnter if cmd && !alt => self.start_slideshow(),
            KeyCode::Enter | KeyCode::NumpadEnter => self.nav_enter(),
            KeyCode::KeyU if cmd && !shift && !alt => {
                self.run_ui(Command::AutoTone(PhotosParams::default()))
            }
            KeyCode::KeyV if !cmd && !alt => self.run_ui(Command::Monochrome(MonochromeParams {
                on: None,
                photos: Photos::Selected,
            })),
            KeyCode::KeyV if cmd && shift && !alt && self.has_copied_settings() => {
                self.request_bulk(ui::BulkKind::ApplySettings)
            }
            KeyCode::KeyY if self.mode == ViewMode::Loupe && !cmd && !alt => self.toggle_compare(),
            KeyCode::KeyF if loupe && !cmd && !alt => self.toggle_fullscreen(),
            // Escape undoes Enter one step per press and stops at the Grid
            // or Folders. Leaving the Grid for Folders also clears the selection.
            KeyCode::Escape => {
                if CHROME_ORDER.contains(&self.focus) {
                    self.focus = self.main_focus;
                    self.focus_level = FocusLevel::Selected;
                    self.on_focus_changed();
                } else if self.focus == Region::Develop {
                    self.focus = Region::Detail;
                    self.focus_level = FocusLevel::Selected;
                    self.on_focus_changed();
                } else if self.focus == Region::Detail {
                    self.enter_grid();
                } else if self.on_results() {
                    self.clear_search();
                } else if self.focus == Region::Grid
                    && self.focus_level == FocusLevel::Selected
                    && self.region_available(Region::Folders)
                {
                    self.focus = Region::Folders;
                    self.focus_level = FocusLevel::Selected;
                    self.on_focus_changed();
                    self.sel = None;
                    self.selected.clear();
                    self.anchor = None;
                } else if self.focus_level == FocusLevel::Entered {
                    self.focus_level = FocusLevel::Selected;
                }
                self.request_redraw();
            }

            KeyCode::KeyZ if cmd && !alt && !shift => self.run_ui(Command::Undo),
            KeyCode::KeyZ if cmd && !alt && shift => self.run_ui(Command::Redo),
            KeyCode::KeyA if cmd && self.mode == ViewMode::Grid => {
                self.run_ui(select(SelectWord::All))
            }
            KeyCode::KeyC if cmd && shift => self.copy_settings(),
            KeyCode::KeyN if cmd && shift => self.prompt_save_preset(),
            KeyCode::Delete if shift && self.selection_has_group() => self.request_delete_group(),
            KeyCode::Delete if !self.group_picks().is_empty() => self.request_delete_picks(),
            KeyCode::Delete => self.request_bulk(ui::BulkKind::Delete),

            KeyCode::ArrowLeft => self.nav_arrow(-1, 0, shift),
            KeyCode::ArrowRight => self.nav_arrow(1, 0, shift),
            KeyCode::ArrowUp => self.nav_arrow(0, -1, shift),
            KeyCode::ArrowDown => self.nav_arrow(0, 1, shift),

            KeyCode::PageUp if matches!(self.focus, Region::Detail | Region::Develop) => {
                self.step_loupe(false)
            }
            KeyCode::PageDown if matches!(self.focus, Region::Detail | Region::Develop) => {
                self.step_loupe(true)
            }

            _ => {}
        }
    }
}

fn rotate(clockwise: bool) -> Command {
    Command::Rotate(RotateParams {
        clockwise,
        photos: Photos::Selected,
    })
}

fn zoom(zoom: Zoom) -> Command {
    Command::Zoom(ZoomParams { zoom })
}

fn view(mode: View) -> Command {
    Command::View(ViewParams { mode })
}

fn select(word: SelectWord) -> Command {
    Command::Select(SelectParams {
        photos: Selection::Word(word),
    })
}

fn flag(flag: FlagChange) -> Command {
    Command::Flag(FlagParams {
        flag,
        photos: Photos::Selected,
    })
}

impl App {
    /// Presses Cmd+Z, or Cmd+Shift+Z for `redo`, as the header buttons do:
    /// the TouchUp tool's own undo, the input rules and the read-only gate
    /// all follow the keyboard's.
    pub(crate) fn press_undo(&mut self, redo: bool) {
        let mods = if redo {
            winit::keyboard::ModifiersState::SUPER | winit::keyboard::ModifiersState::SHIFT
        } else {
            winit::keyboard::ModifiersState::SUPER
        };
        let held = std::mem::replace(&mut self.modifiers, mods);
        self.handle_key(KeyCode::KeyZ);
        self.modifiers = held;
    }
}

/// Whether `handle_key` binds the key to an edit of the open folder's
/// photos: a rating, label, flag, rotation, group, crop, mask, touch-up,
/// develop edit, paste, undo, redo or delete. Keep in step with `handle_key`.
fn key_edits_folder(code: KeyCode, cmd: bool, shift: bool, alt: bool, loupe: bool) -> bool {
    if !cmd && !alt && digit_of(code).is_some() {
        return true;
    }
    match code {
        KeyCode::BracketLeft | KeyCode::BracketRight => cmd && !alt,
        KeyCode::KeyK | KeyCode::KeyM | KeyCode::KeyR | KeyCode::KeyP | KeyCode::KeyX => {
            !cmd && !alt
        }
        KeyCode::Backquote => !cmd && !alt,
        KeyCode::KeyQ => loupe && !cmd && !alt,
        KeyCode::KeyG => cmd && !alt,
        KeyCode::KeyU => !alt && (!cmd || !shift),
        KeyCode::KeyV => !alt && (!cmd || shift),
        KeyCode::KeyZ => cmd && !alt,
        KeyCode::Delete => true,
        // Deletes the selected mask or touch-up spot.
        KeyCode::Backspace => !cmd,
        _ => false,
    }
}

/// Whether `key_edits_folder`'s key changes only stars, flags or labels, or
/// undoes a step, which on a search's page is always one of those.
fn key_marks(code: KeyCode, cmd: bool, alt: bool) -> bool {
    match code {
        KeyCode::KeyP | KeyCode::KeyX | KeyCode::KeyU | KeyCode::Backquote => !cmd && !alt,
        KeyCode::KeyZ => cmd && !alt,
        _ => !cmd && !alt && digit_of(code).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::nav::tests::group_photos;
    use crate::navigation::Playlist;
    use crate::sidecar::Flag;
    use std::collections::BTreeSet;
    use winit::keyboard::ModifiersState;

    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    const CMD: ModifiersState = ModifiersState::SUPER;
    #[cfg(not(all(not(target_arch = "wasm32"), target_os = "macos")))]
    const CMD: ModifiersState = ModifiersState::CONTROL;

    fn folder_app(photos: usize) -> (App, Vec<PathBuf>) {
        let (mut app, _, paths) = crate::app::test_support::folder_app("keys-test", photos);
        app.focus = Region::Grid;
        app.sel = Some(0);
        (app, paths)
    }

    /// An editor showing a 1000x1000 photo in a 500x500 viewport, so fit is 0.5.
    fn editor_app() -> (App, Vec<PathBuf>) {
        let (mut app, paths) = folder_app(2);
        app.mode = ViewMode::Loupe;
        app.develop_open = true;
        app.focus = Region::Detail;
        app.want = Some(paths[0].clone());
        app.shown = Shown::Preview(paths[0].clone(), 1000, 1000);
        app.source_size = Some((1000, 1000));
        app.loupe_viewport = Some((0, 0, 500, 500));
        app.fit_to_window();
        (app, paths)
    }

    fn press(app: &mut App, mods: ModifiersState, code: KeyCode) {
        app.modifiers = mods;
        app.handle_key(code);
    }

    fn assert_zoom(app: &App, want: f32) {
        assert!(
            (app.zoom() - want).abs() < 1e-4,
            "zoom {} != {want}",
            app.zoom()
        );
    }

    #[test]
    fn space_opens_the_selected_photo_from_the_library() {
        let (mut app, _) = folder_app(2);
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert_eq!(app.mode, ViewMode::Loupe);
    }

    /// Esc used to walk out of the app and end at a quit prompt that a
    /// further Esc confirmed. Now the chain stops at Folders and stays there.
    #[test]
    fn esc_from_a_fresh_grid_never_leaves_the_library() {
        let (mut app, _) = folder_app(2);
        for _ in 0..5 {
            press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        }
        assert_eq!(app.mode, ViewMode::Grid);
        assert_eq!(app.focus, Region::Folders);
        assert_eq!(app.focus_level, FocusLevel::Selected);
    }

    /// Esc out of the Loupe must end Compare and the Masks tab the same way
    /// every other route into the Grid does, not land in the Grid with them
    /// still on.
    #[test]
    fn esc_from_the_loupe_ends_compare_and_the_masks_tab() {
        let (mut app, _) = editor_app();
        app.set_develop_tab(DevelopTab::Masks);
        app.set_group_view(GroupView::Compare);
        assert_eq!(app.focus, Region::Detail);

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);

        assert_eq!(app.mode, ViewMode::Grid);
        assert_eq!(app.group_view(), GroupView::Edit, "Compare ended");
        assert_eq!(app.develop_tab(), DevelopTab::Sliders, "back on Sliders");
    }

    #[test]
    fn an_open_delete_confirm_swallows_keys_until_esc_cancels_it() {
        let (mut app, paths) = folder_app(3);
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, ModifiersState::empty(), KeyCode::Delete);
        assert!(app.confirm_open(), "Delete asks first");
        let painted = crate::app::test_support::settled(&mut app);
        let t = crate::i18n::t();
        assert!(
            painted.has(t.bulk_delete) && !painted.has(t.confirm),
            "the dialog names its action, not a generic Confirm: {:?}",
            painted.texts()
        );

        for code in [KeyCode::Digit2, KeyCode::KeyG, KeyCode::ArrowRight] {
            press(&mut app, ModifiersState::empty(), code);
        }
        assert!(app.confirm_open(), "the dialog is still open");
        assert!(
            paths.iter().all(|p| app.rating_of(p) == 0),
            "2 did not rate the photos behind the dialog"
        );
        assert_eq!(app.sel, Some(0), "the arrow did not move the selection");

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.confirm_open(), "Esc cancels");
        assert_eq!(
            (app.focus, app.selection_count()),
            (Region::Grid, 3),
            "and does nothing else, so focus and the selection stay"
        );
        assert!(paths.iter().all(|p| p.exists()), "nothing was deleted");
    }

    #[test]
    fn a_digit_rates_every_selected_photo_without_asking() {
        let (mut app, paths) = folder_app(3);
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit4);
        assert!(!app.confirm_open(), "no confirmation");
        assert!(paths.iter().all(|p| app.rating_of(p) == 4));
        press(&mut app, ModifiersState::empty(), KeyCode::Digit0);
        assert!(
            paths.iter().all(|p| app.rating_of(p) == 0),
            "0 clears them all"
        );
    }

    #[test]
    fn cmd_z_takes_back_a_rating_made_with_a_digit() {
        let (mut app, paths) = folder_app(3);
        app.select_single(1);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit4);
        assert_eq!(app.rating_of(&paths[1]), 4);
        press(&mut app, CMD, KeyCode::KeyZ);
        assert_eq!(app.rating_of(&paths[1]), 0);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyZ);
        assert_eq!(app.rating_of(&paths[1]), 4);
    }

    #[test]
    fn a_digit_with_one_photo_selected_rates_only_that_photo() {
        let (mut app, paths) = folder_app(3);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        let ratings: Vec<u8> = paths.iter().map(|p| app.rating_of(p)).collect();
        assert_eq!(ratings, [3, 0, 0]);
    }

    #[test]
    fn enter_runs_the_pending_bulk_action() {
        let (mut app, paths) = folder_app(3);
        press(&mut app, CMD, KeyCode::KeyA);
        let look = crate::develop::Adjustments {
            exposure: 0.5,
            ..Default::default()
        };
        app.copied_settings = Some(crate::app::folder_store::CopiedSettings {
            masks: Vec::new(),
            touchups: Vec::new(),
            path: paths[0].clone(),
            adj: look,
            items: crate::develop::copy::CopyItems::LOOK,
        });
        app.request_bulk(ui::BulkKind::ApplySettings);
        assert!(app.confirm_open(), "applying a look asks first");
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert!(!app.confirm_open());
        assert!(
            paths
                .iter()
                .all(|p| app.folder_store.adjustments(p).exposure == 0.5),
            "every photo got the look"
        );
        assert_eq!(
            app.mode,
            ViewMode::Grid,
            "Enter did not also open the Loupe"
        );
    }

    #[test]
    fn esc_cancels_a_preset_delete_and_enter_confirms_it() {
        let (mut app, _) = editor_app();
        app.presets.add("Golden", Default::default(), Vec::new());
        let id = app.presets.presets()[0].id;
        app.apply_ui_actions(vec![ui::UiAction::RequestDeletePreset(id)]);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        assert_eq!(app.selected_rating(), 0);
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.confirm_open() && app.presets.get(id).is_some());

        app.apply_ui_actions(vec![ui::UiAction::RequestDeletePreset(id)]);
        press(&mut app, ModifiersState::empty(), KeyCode::NumpadEnter);
        assert!(!app.confirm_open() && app.presets.get(id).is_none());
    }

    #[test]
    fn cmd_comma_opens_settings_and_holds_other_keys_until_esc() {
        let (mut app, _) = folder_app(2);
        press(&mut app, CMD, KeyCode::Comma);
        assert!(app.show_settings());
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert_eq!(
            app.mode,
            ViewMode::Grid,
            "Space waits while Settings is open"
        );
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.show_settings());
        press(&mut app, CMD, KeyCode::Comma);
        press(&mut app, CMD, KeyCode::Comma);
        assert!(!app.show_settings(), "Cmd+, closes it again");
    }

    /// Real clicks through the whole UI: the landing page's Settings button
    /// opens the dialog, and its choices ask for a theme and a language. The
    /// theme and language actions are checked, not applied, because applying
    /// them would write the user's saved preferences.
    #[test]
    fn settings_opens_from_the_landing_page_and_its_choices_ask_for_changes() {
        use crate::app::test_support::{click, settled};
        use crate::i18n::{t, Lang};
        use crate::ui::{theme::Theme, UiAction};

        let mut app = App::new(None);
        let painted = settled(&mut app);
        let (actions, _) = click(&mut app, painted.pos_of(t().settings));
        assert_eq!(actions, vec![UiAction::ToggleSettings]);
        app.apply_ui_actions(actions);
        assert!(app.show_settings());

        let painted = settled(&mut app);
        assert!(
            painted.has(t().settings_theme) && painted.has(t().settings_language),
            "{:?}",
            painted.texts()
        );
        let (actions, painted) = click(&mut app, painted.pos_of(t().theme_light));
        assert_eq!(actions, vec![UiAction::SetTheme(Theme::Light)]);

        let other = if crate::i18n::lang() == Lang::En {
            Lang::ZhHans
        } else {
            Lang::En
        };
        let (actions, painted) = click(&mut app, painted.pos_of(other.name()));
        assert_eq!(actions, vec![UiAction::SetLanguage(other)]);

        let (actions, _) = click(&mut app, painted.pos_of(t().close));
        assert_eq!(actions, vec![UiAction::CloseSettings]);
    }

    /// Settings follows the form layout: a section header over rows whose
    /// labels share one column and whose values start level with them.
    #[test]
    fn settings_lays_out_as_a_form() {
        use crate::app::test_support::settled;
        use crate::i18n::t;

        let mut app = App::new(None);
        app.apply_ui_actions(vec![crate::ui::UiAction::ToggleSettings]);
        let painted = settled(&mut app);
        let header = painted.pos_of(t().form_general);
        let theme = painted.pos_of(t().settings_theme);
        let language = painted.pos_of(t().settings_language);
        let dark = painted.pos_of(t().theme_dark);

        assert!(header.y < theme.y, "the section header sits above its rows");
        assert_eq!(theme.x, language.x, "labels share one column");
        assert!(dark.x > theme.x, "the value is right of its label");
        assert!(
            (dark.y - theme.y).abs() < 3.0,
            "the first value is level with its label"
        );
        assert!(
            language.y > painted.pos_of(t().theme_medium).y,
            "rows are top aligned, not centered"
        );
    }

    /// The Info page is a stacked form: each group's header above its rows,
    /// each label over its value, sharing its left edge.
    #[test]
    fn info_panel_lays_out_as_a_form() {
        use crate::app::test_support::settled;
        use crate::i18n::t;

        let (mut app, _) = folder_app(2);
        app.sel = Some(0);
        app.side_page = crate::app::SidePage::Info;
        let painted = settled(&mut app);
        let header = painted.pos_of(t().info_file);
        let name = painted.pos_of(t().info_name);
        let value = painted.pos_of(
            &app.selected_path()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy(),
        );

        assert!(header.y < name.y, "the group title heads its rows");
        assert!(value.y > name.y, "the value is under its label");
        assert!(
            (value.x - name.x).abs() < 1.0,
            "the value shares its label's left edge"
        );
    }

    #[test]
    fn the_header_offers_settings_once_a_folder_is_open() {
        use crate::app::test_support::{click, settled};
        use crate::i18n::t;

        let (mut app, _) = folder_app(2);
        let painted = settled(&mut app);
        let (actions, _) = click(&mut app, painted.pos_of(t().settings));
        assert_eq!(actions, vec![crate::ui::UiAction::ToggleSettings]);
    }

    #[test]
    fn the_filmstrip_shows_one_dot_per_star() {
        use crate::app::test_support::settled;

        let (mut app, _) = editor_app();
        assert!(app.filmstrip_visible());
        let star = crate::ui::theme::colors(&app.egui_ctx).star;
        let dots = |app: &mut App| settled(app).circles_filled(star);

        assert!(dots(&mut app).is_empty(), "unrated photos show no dots");

        app.set_rating(3);
        let first = dots(&mut app);
        assert_eq!(first.len(), 3);

        app.sel = Some(1);
        app.set_rating(5);
        let both = dots(&mut app);
        assert_eq!(both.len(), 8);
        let first_right = first.iter().map(|p| p.x).fold(f32::MIN, f32::max);
        assert_eq!(
            both.iter().filter(|p| p.x > first_right).count(),
            5,
            "the second cell's dots sit right of the first's"
        );
    }

    #[test]
    fn left_and_right_step_photos_in_the_editor() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.sel, Some(1));
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowLeft);
        assert_eq!(app.sel, Some(0));
    }

    #[test]
    fn f_shows_only_the_photo_and_esc_leaves_it() {
        use crate::app::test_support::settled;

        let (mut app, paths) = editor_app();
        let name = paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let name = name.unwrap_or_default();
        assert!(settled(&mut app).has(&name));
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(app.fullscreen_shown());
        let painted = settled(&mut app);
        assert!(painted.texts().is_empty(), "painted {:?}", painted.texts());
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.fullscreen_shown());
        assert_eq!(app.mode, ViewMode::Loupe);
        assert!(settled(&mut app).has(&name));
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(!app.fullscreen_shown());
    }

    #[test]
    fn a_slide_show_steps_every_five_seconds_and_ends_with_full_screen() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        assert!(app.fullscreen_shown() && app.slideshow_playing());
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0);
        assert_eq!(app.sel, Some(0), "the first photo gets its time");
        let next = next.unwrap_or(t0);
        assert!(next > t0 + Duration::from_secs(4));
        app.tick_slideshow(next);
        assert_eq!(app.sel, Some(1));
        let next = next + Duration::from_secs(5);
        app.tick_slideshow(next);
        assert_eq!(app.sel, Some(0), "after the last photo, back to the first");

        // A photo the user steps to gets the full five seconds.
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.sel, Some(1));
        let later = next + Duration::from_secs(4);
        app.tick_slideshow(later);
        app.tick_slideshow(later + Duration::from_secs(4));
        assert_eq!(app.sel, Some(1));

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.fullscreen_shown() && !app.slideshow_playing());
        assert_eq!(app.tick_slideshow(later + Duration::from_secs(60)), None);
        assert_eq!(app.sel, Some(1), "the slide show stopped with the view");
    }

    #[test]
    fn a_slide_show_waits_while_a_dialog_is_open_and_gives_the_photo_its_time_after() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);

        press(&mut app, ModifiersState::empty(), KeyCode::Delete);
        assert!(app.confirm_open(), "Delete asks first");
        for waited in [0, 6, 60] {
            app.tick_slideshow(next + Duration::from_secs(waited));
            assert_eq!(app.sel, Some(0), "the dialog is about this photo");
        }

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.confirm_open() && app.fullscreen_shown());
        let closed = next + Duration::from_secs(60);
        let resumed = app.tick_slideshow(closed).unwrap_or(closed);
        assert_eq!(app.sel, Some(0), "it gets its full time after the dialog");
        assert!(resumed > closed + Duration::from_secs(4));
        app.tick_slideshow(resumed);
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn a_slide_show_waits_while_a_preset_is_being_named() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);

        press(
            &mut app,
            ModifiersState::SUPER | ModifiersState::SHIFT,
            KeyCode::KeyN,
        );
        assert!(app.preset_name_edit().is_some(), "the prompt is open");
        for waited in [0, 6, 60] {
            app.tick_slideshow(next + Duration::from_secs(waited));
            assert_eq!(app.sel, Some(0), "the preset takes this photo's look");
        }
    }

    #[test]
    fn a_slide_show_fills_the_screen_and_pans_down_a_photo_taller_than_it_or_fits_it() {
        use crate::app::SlideshowSettings;
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, _) = editor_app();
        app.loupe_viewport = Some((0, 0, 800, 400));
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.pin_slide_direction(false);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        let start = next - Duration::from_secs(5);
        // The 1000 px square photo fills the 800 px width, 800 px tall.
        app.tick_slideshow(start);
        assert_eq!(app.slide_view(), Some((0.8, (0.0, 0.0))), "the top first");
        app.tick_slideshow(start + Duration::from_millis(2500));
        assert_eq!(app.slide_view(), Some((0.8, (0.0, -200.0))));
        // Zoom to Fill off fits the photo's height, 200 px in from each side.
        app.set_slideshow_settings(SlideshowSettings {
            fill: false,
            ..SlideshowSettings::default()
        });
        assert_eq!(app.slide_view(), Some((0.4, (200.0, 0.0))));
        app.set_slideshow_settings(SlideshowSettings::default());
        app.tick_slideshow(next - Duration::from_millis(1));
        let (_, (_, y)) = app.slide_view().unwrap_or_default();
        assert!((y + 400.0).abs() < 0.1, "the bottom last: {y}");
        app.tick_slideshow(next);
        assert_eq!(app.sel, Some(1));
        // The next photo hasn't loaded, so only its start is known.
        let pan = app.slide_view().map(|(_, pan)| pan);
        assert_eq!(pan, Some((0.0, 0.0)), "the next photo's top");
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert_eq!(app.slide_view(), None, "the show's zoom ends with it");
    }

    #[test]
    fn a_slide_show_starts_a_photo_with_faces_at_the_edge_farthest_from_them_and_ends_zoomed_in() {
        use crate::scoring::facequality::{FaceBounds, FaceFrame, FaceQuality};
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = editor_app();
        app.loupe_viewport = Some((0, 0, 800, 400));
        // A face high on the square photo, so the show starts at the bottom.
        app.faces.seed(
            paths[0].clone(),
            FaceQuality {
                faces: 1,
                min_eye_openness: None,
                frame: Some(FaceFrame {
                    center: (0.5, 0.15),
                    side: 0.2,
                }),
                bounds: Some(FaceBounds {
                    left: 0.4,
                    top: 0.1,
                    right: 0.6,
                    bottom: 0.2,
                }),
            },
        );
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        let start = next - Duration::from_secs(5);
        app.tick_slideshow(start);
        assert_eq!(
            app.slide_view(),
            Some((0.8, (0.0, -400.0))),
            "the bottom first"
        );
        // Part way, the box is not yet on screen. The view is closing in as it goes.
        app.tick_slideshow(start + Duration::from_millis(500));
        assert!(app.slide_face_box().is_some_and(|[_, top, _, _]| top < 0.0));
        app.tick_slideshow(start + Duration::from_millis(2500));
        let [left, top, right, bottom] = app.slide_face_box().unwrap_or_default();
        assert!(
            left >= 0.0 && top >= 0.0 && right <= 800.0 && bottom <= 400.0,
            "the whole box shows by the middle: {left} {top} {right} {bottom}"
        );
        let (zoom, _) = app.slide_view().unwrap_or_default();
        assert!(zoom > 0.8 && zoom < 1.2, "still zooming: {zoom}");
        app.tick_slideshow(next - Duration::from_millis(1));
        let (zoom, (x, y)) = app.slide_view().unwrap_or_default();
        assert!((zoom - 1.2).abs() < 1e-3, "1.5 times the fill zoom: {zoom}");
        assert!(
            (x + 200.0).abs() < 1.0 && y.abs() < 1.0,
            "on the face: {x} {y}"
        );
    }

    /// A shown square photo with one face box (0.4 to 0.6 across, 0.1 to 0.2
    /// down) in an 800 x 400 area, seeded as analyzed, with the show playing
    /// on its last instant.
    fn face_show_at_the_end(setup: impl FnOnce(&mut App, &Path)) -> App {
        use crate::scoring::facequality::{FaceBounds, FaceQuality};
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = editor_app();
        app.loupe_viewport = Some((0, 0, 800, 400));
        setup(&mut app, &paths[0]);
        app.faces.seed(
            paths[0].clone(),
            FaceQuality {
                faces: 1,
                min_eye_openness: None,
                frame: Some(crate::scoring::facequality::FaceFrame {
                    center: (0.5, 0.15),
                    side: 0.2,
                }),
                bounds: Some(FaceBounds {
                    left: 0.4,
                    top: 0.1,
                    right: 0.6,
                    bottom: 0.2,
                }),
            },
        );
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        app.tick_slideshow(next - Duration::from_millis(1));
        app
    }

    /// Where a face box centered at `c`, in pixels of the 1000 px photo as
    /// shown, lands on the 800 x 400 screen when the view ends 1.2 times in.
    /// The view can't go past the photo's edge, so a box near it sits off
    /// center.
    fn end_screen_center(c: (f32, f32)) -> (f32, f32) {
        let view = (800.0 / 1.2, 400.0 / 1.2);
        let at = |c: f32, view: f32| c.clamp(view / 2.0, 1000.0 - view / 2.0);
        (
            400.0 + (c.0 - at(c.0, view.0)) * 1.2,
            200.0 + (c.1 - at(c.1, view.1)) * 1.2,
        )
    }

    fn centered(box_on_screen: [f32; 4]) -> (f32, f32, f32, f32) {
        let [l, t, r, b] = box_on_screen;
        ((l + r) / 2.0, (t + b) / 2.0, r - l, b - t)
    }

    #[test]
    fn a_slide_show_ends_on_the_faces_of_a_photo_turned_a_quarter() {
        // Turned clockwise, the box that sat high in the photo is at its
        // right, 100 px wide and 200 tall, and the view ends 1.2 times in.
        // It is too near the photo's right edge to be centered.
        let app = face_show_at_the_end(|app, path| {
            app.rotations.insert(path.to_path_buf(), 1);
        });
        let (cx, cy, w, h) = centered(app.slide_face_box().unwrap_or_default());
        let (want_x, want_y) = end_screen_center((850.0, 500.0));
        assert!(
            (cx - want_x).abs() < 1.0 && (cy - want_y).abs() < 1.0,
            "{cx} {cy} not {want_x} {want_y}"
        );
        assert!((want_x - 400.0).abs() > 100.0, "turned, it is off center");
        assert!(
            (w - 120.0).abs() < 1.0 && (h - 240.0).abs() < 1.0,
            "{w} {h}"
        );
    }

    #[test]
    fn a_slide_show_ends_on_the_faces_of_a_straightened_photo() {
        use crate::develop::{Adjustments, Straighten};
        let degrees = 10.0;
        let app = face_show_at_the_end(|app, path| {
            let adjustments = Adjustments {
                straighten: degrees,
                ..Adjustments::default()
            };
            app.edits.insert(path.to_path_buf(), adjustments);
        });
        // The box's corners, where the straighten puts them on the canvas.
        let turn = Straighten::new(degrees, 1000.0, 1000.0);
        let corners =
            [(0.4, 0.1), (0.6, 0.1), (0.4, 0.2), (0.6, 0.2)].map(|(u, v)| turn.to_canvas(u, v));
        let [min_u, max_u] =
            [f32::min, f32::max].map(|f| corners.iter().map(|c| c.0).fold(corners[0].0, f));
        let [min_v, max_v] =
            [f32::min, f32::max].map(|f| corners.iter().map(|c| c.1).fold(corners[0].1, f));
        assert!(
            ((min_u + max_u) / 2.0 - 0.5).abs() > 0.02,
            "the test needs the straighten to move the box"
        );
        let (cx, cy, w, h) = centered(app.slide_face_box().unwrap_or_default());
        let centre = ((min_u + max_u) * 500.0, (min_v + max_v) * 500.0);
        let (want_x, want_y) = end_screen_center(centre);
        assert!(
            (cx - want_x).abs() < 1.0 && (cy - want_y).abs() < 1.0,
            "{cx} {cy} not {want_x} {want_y}"
        );
        // The view ends 1.2 times in on the 1000 px photo.
        let (want_w, want_h) = ((max_u - min_u) * 1200.0, (max_v - min_v) * 1200.0);
        assert!(
            (w - want_w).abs() < 2.0 && (h - want_h).abs() < 2.0,
            "{w}x{h} not {want_w}x{want_h}"
        );
    }

    #[test]
    fn a_slide_show_gives_a_photo_its_time_only_once_its_faces_are_known() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, _) = editor_app();
        app.loupe_viewport = Some((0, 0, 800, 400));
        app.start_face_pool();
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.pin_slide_direction(false);
        let t0 = Instant::now();
        // Nothing has collected the analysis yet, so the time doesn't run.
        for waited in [1, 2] {
            let now = t0 + Duration::from_secs(waited);
            assert!(app
                .tick_slideshow(now)
                .is_some_and(|at| at < now + Duration::from_secs(1)));
            assert_eq!(app.sel, Some(0), "still on the first photo");
            assert_eq!(app.slide_view(), Some((0.8, (0.0, 0.0))));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.faces.submitted() > 0 {
            app.poll_face_quality();
            assert!(Instant::now() < deadline, "the analysis never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Its faces are known, and the time starts from here.
        let now = t0 + Duration::from_secs(2);
        let next = app.tick_slideshow(now).unwrap_or(now);
        assert_eq!(next, now + Duration::from_secs(5));
        app.tick_slideshow(now + Duration::from_millis(2500));
        assert_eq!(app.slide_view(), Some((0.8, (0.0, -200.0))));
    }

    #[test]
    fn a_slide_show_stops_waiting_for_faces_that_never_come_and_pans_without_them() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = editor_app();
        app.loupe_viewport = Some((0, 0, 800, 400));
        app.start_face_pool();
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.pin_slide_direction(false);
        // Asked for and never answered: marked pending with no job behind it.
        app.faces.mark_pending(paths[0].clone());
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        for ms in (0..3000).step_by(500) {
            app.tick_slideshow(at(ms));
            assert_eq!(app.slide_view(), Some((0.8, (0.0, 0.0))), "held at {ms} ms");
        }
        app.tick_slideshow(at(3000));
        app.tick_slideshow(at(5500));
        let (_, (_, y)) = app.slide_view().unwrap_or_default();
        assert!(y < -50.0, "panning without faces: {y}");
        assert_eq!(app.sel, Some(0));
        // Its time runs from where the wait ended, so the next photo follows.
        app.tick_slideshow(at(3000 + 5000));
        assert_eq!(app.sel, Some(1));
    }

    /// A square image `side` pixels across, as a decode lands.
    fn decoded(side: u32) -> std::sync::Arc<crate::decode::image_decode::DecodedImage> {
        use crate::decode::image_decode::{DecodedImage, DecodedImageFields, PixelFormat};
        std::sync::Arc::new(DecodedImage::new_tracked(DecodedImageFields {
            width: side,
            height: side,
            rgba: vec![0; (side * side * 4) as usize],
            pixel_format: PixelFormat::Srgb8,
        }))
    }

    /// Gives every photo a known source size of `side` pixels square.
    fn sized(app: &mut App, paths: &[PathBuf], side: u32) {
        for p in paths {
            app.exif_cache.insert(
                p.clone(),
                crate::decode::image_decode::ImageMetadata {
                    source_size: Some((side, side)),
                    ..Default::default()
                },
            );
        }
    }

    /// Lands the preview decode of `path`.
    fn land_preview(app: &mut App, path: &Path) {
        use crate::jobs::thumbnail::Origin;
        let target = app.preview_px();
        if let Some(loader) = &mut app.loader {
            loader.insert_preview_external(path.to_path_buf(), target, decoded(2), Origin::Decoded);
        }
    }

    /// A Loupe on the first of `n` small photos, with a loader whose decodes
    /// land only when a test lands them.
    fn decoding_app(n: usize) -> (App, Vec<PathBuf>) {
        let (mut app, paths) = folder_app(n);
        app.mode = ViewMode::Loupe;
        app.sel = Some(0);
        app.want = Some(paths[0].clone());
        app.shown = Shown::Preview(paths[0].clone(), 1000, 1000);
        app.loupe_viewport = Some((0, 0, 500, 500));
        app.fit_to_window();
        app.loader = Some(crate::jobs::loader::Loader::queue_only_for_test());
        sized(&mut app, &paths, 100);
        (app, paths)
    }

    #[test]
    fn a_slide_shows_first_photo_shows_at_once_and_its_time_starts_once_decoded() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(2);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.pin_slide_direction(false);
        assert!(
            !app.slide_waiting(),
            "a show with no window has nothing to wait for"
        );
        app.wait_for_first_photo();
        // Only the thumbnail is up, and it shows: nothing covers it.
        app.shown = Shown::Thumb(paths[0].clone());
        let t0 = Instant::now();
        for s in [0, 1, 11, 30] {
            let at = t0 + Duration::from_secs(s);
            let next = app.tick_slideshow(at);
            assert!(next.is_some_and(|n| n < at + Duration::from_millis(100)));
            assert!(app.slide_waiting(), "no time has run at {s} s");
            assert_eq!(app.sel, Some(0));
        }
        // The preview lands, and the photo's time starts from there.
        land_preview(&mut app, &paths[0]);
        let loaded = t0 + Duration::from_secs(31);
        let next = app.tick_slideshow(loaded);
        assert!(!app.slide_waiting());
        assert_eq!(next, Some(loaded + Duration::from_secs(5)));
    }

    #[test]
    fn a_slide_shows_first_photo_gets_its_time_when_its_decode_fails() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(2);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.wait_for_first_photo();
        let t0 = Instant::now();
        app.tick_slideshow(t0);
        assert!(app.slide_waiting());
        let target = app.preview_px();
        if let Some(loader) = &mut app.loader {
            loader.fail_preview_for_test(paths[0].clone(), target);
        }
        app.tick_slideshow(t0 + Duration::from_millis(100));
        assert!(
            !app.slide_waiting(),
            "a photo that cannot decode must not hold the show"
        );
    }

    #[test]
    fn a_slide_show_holds_a_photo_however_long_the_next_one_takes() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(2);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);

        // Time is up, but only the next photo's thumbnail could be shown.
        for s in [1, 11, 30, 59] {
            let at = next + Duration::from_secs(s);
            let again = app.tick_slideshow(at);
            assert_eq!(app.sel, Some(0), "the photo stays up at {s} s");
            assert!(again.is_some_and(|n| n < at + Duration::from_millis(100)));
        }
        land_preview(&mut app, &paths[1]);
        let stepped = next + Duration::from_secs(59) + Duration::from_millis(100);
        let until = app.tick_slideshow(stepped);
        assert_eq!(app.sel, Some(1), "it steps once the next photo is decoded");
        // The wait is not taken out of the next photo's time: it shows
        // sharp for its full five seconds from the step.
        assert_eq!(until, Some(stepped + Duration::from_secs(5)));
        app.tick_slideshow(stepped + Duration::from_millis(4900));
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn a_slide_show_waits_for_the_final_decode_not_a_quick_pass() {
        use crate::jobs::thumbnail::Origin;
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(2);
        let target = app.preview_px();
        // The first photo is only a quick pass, smaller than the target.
        if let Some(loader) = &mut app.loader {
            loader.insert_speed((paths[0].clone(), target), decoded(2), Origin::Decoded);
        }
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        app.wait_for_first_photo();
        let t0 = Instant::now();
        app.tick_slideshow(t0 + Duration::from_secs(1));
        assert!(app.slide_waiting(), "a quick pass does not start the clock");
        land_preview(&mut app, &paths[0]);
        app.tick_slideshow(t0 + Duration::from_secs(2));
        assert!(!app.slide_waiting(), "the final decode starts the clock");

        // The next photo's quick pass does not let the show step either.
        if let Some(loader) = &mut app.loader {
            loader.insert_speed((paths[1].clone(), target), decoded(2), Origin::Decoded);
        }
        let next = app.tick_slideshow(t0 + Duration::from_secs(2));
        let up = next.unwrap_or(t0) + Duration::from_secs(1);
        app.tick_slideshow(up);
        assert_eq!(app.sel, Some(0), "the previous photo stays up");
        land_preview(&mut app, &paths[1]);
        app.tick_slideshow(up + Duration::from_millis(100));
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn a_filled_slide_of_a_photo_larger_than_its_preview_waits_for_the_full_decode() {
        use crate::jobs::thumbnail::Origin;
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(2);
        assert!(app.slideshow_settings.fill);
        let big = app.preview_px() * 3;
        sized(&mut app, &paths, big);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        land_preview(&mut app, &paths[1]);
        let up = next + Duration::from_secs(1);
        app.tick_slideshow(up);
        assert_eq!(
            app.sel,
            Some(0),
            "a preview the slide would blow up does not count"
        );
        if let Some(loader) = &mut app.loader {
            loader.insert_full_external(paths[1].clone(), decoded(2), Origin::Decoded);
        }
        app.tick_slideshow(up + Duration::from_millis(100));
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn a_slide_show_lets_the_shown_full_go_when_the_next_ones_will_not_fit_beside_it() {
        use crate::jobs::cache_limits::CacheLimits;
        use crate::jobs::loader::Loader;
        use crate::jobs::thumbnail::Origin;

        for (full_bytes, keeps_shown) in [(CacheLimits::PLATFORM.full_bytes, true), (100, false)] {
            let (mut app, paths) = decoding_app(2);
            app.loader = Some(Loader::queue_only_with_limits_for_test(CacheLimits {
                full_bytes,
                ..CacheLimits::PLATFORM
            }));
            let big = app.preview_px() * 3;
            sized(&mut app, &paths, big);
            if let Some(loader) = &mut app.loader {
                loader.insert_full_external(paths[0].clone(), decoded(4), Origin::Decoded);
            }
            app.shown = Shown::Full(paths[0].clone());
            press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
            app.sync_loupe_tiers();
            let held = app.loader.as_ref().map(|l| l.held().fulls.clone());
            assert_eq!(
                held.is_some_and(|f| f.contains(&paths[0])),
                keeps_shown,
                "full tier of {full_bytes} bytes"
            );
            assert!(
                held_next(&app, &paths[1]),
                "the next photo's full is kept either way"
            );
            assert!(
                !app.full_wanted(),
                "the full on screen is not asked for again"
            );
            let spare = app
                .loader
                .as_ref()
                .and_then(|l| l.queued_full_spare_for_test(&paths[1]));
            let reused = spare.is_some_and(|cap| cap > 0);
            assert_eq!(
                reused, !keeps_shown,
                "the next decode takes over the shown one's memory only when both won't fit"
            );
        }
    }

    fn held_next(app: &App, next: &Path) -> bool {
        app.loader
            .as_ref()
            .is_some_and(|l| l.held().fulls.iter().any(|p| p == next))
    }

    #[test]
    fn a_slide_show_passes_by_a_photo_that_cannot_decode() {
        use web_time::Instant;

        let (mut app, paths) = decoding_app(3);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        let target = app.preview_px();
        if let Some(loader) = &mut app.loader {
            loader.fail_preview_for_test(paths[1].clone(), target);
        }
        land_preview(&mut app, &paths[2]);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        app.tick_slideshow(next);
        assert_eq!(app.sel, Some(2), "the broken photo is never shown");
    }

    #[test]
    fn a_slide_show_passes_by_a_photo_whose_decode_never_reports() {
        use std::time::Duration;
        use web_time::Instant;

        let (mut app, paths) = decoding_app(3);
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        land_preview(&mut app, &paths[2]);
        let t0 = Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        app.tick_slideshow(next);
        app.tick_slideshow(next + Duration::from_secs(59));
        assert_eq!(app.sel, Some(0));
        app.tick_slideshow(next + Duration::from_secs(60));
        app.tick_slideshow(next + Duration::from_secs(61));
        assert_eq!(app.sel, Some(2), "the stuck photo is passed by, not shown");
    }

    #[test]
    fn a_slide_show_from_the_grid_goes_back_to_it() {
        let (mut app, _) = folder_app(3);
        let panels = (app.develop_open, app.side_page);
        let focus = app.focus;
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        assert!(app.slideshow_playing());
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.sel, Some(0), "no selection starts on the first photo");
        let t0 = web_time::Instant::now();
        let next = app.tick_slideshow(t0).unwrap_or(t0);
        app.tick_slideshow(next);
        assert_eq!(app.sel, Some(1));

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.slideshow_playing());
        assert_eq!(app.mode, ViewMode::Grid);
        assert_eq!((app.develop_open, app.side_page), panels);
        assert_eq!(app.focus, focus);
        assert_eq!(app.sel, Some(1), "the Grid selects the last photo shown");

        // Opening Develop from the show keeps the Loupe it opened on.
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert_eq!(app.mode, ViewMode::Loupe);
    }

    #[test]
    fn a_slide_show_keeps_its_duration_and_shuffles_when_random() {
        use crate::app::SlideshowSettings;
        use std::time::Duration;

        let (mut app, _) = folder_app(6);
        app.set_slideshow_settings(SlideshowSettings {
            secs: 2,
            random: true,
            ..SlideshowSettings::default()
        });
        press(&mut app, ModifiersState::SUPER, KeyCode::Enter);
        assert!(app.slideshow_playing());
        let mut now = web_time::Instant::now();
        let mut shown = vec![app.sel];
        for _ in 0..5 {
            let next = app.tick_slideshow(now).unwrap_or(now);
            assert!(next <= now + Duration::from_secs(2), "the 2 s duration");
            now = next;
            app.tick_slideshow(now);
            assert_ne!(Some(&app.sel), shown.last(), "a photo repeated");
            shown.push(app.sel);
        }
        shown.sort_unstable();
        shown.dedup();
        assert_eq!(shown.len(), 6, "six steps show all six photos");
    }

    #[test]
    fn full_screen_alone_plays_no_slide_show() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        let t0 = web_time::Instant::now();
        assert_eq!(app.tick_slideshow(t0), None);
        app.tick_slideshow(t0 + std::time::Duration::from_secs(60));
        assert_eq!(app.sel, Some(0));
        assert!(!app.slideshow_playing());
    }

    #[test]
    fn f_in_the_grid_does_nothing() {
        let (mut app, _) = folder_app(2);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(!app.fullscreen_shown());
        app.sync_fullscreen();
        assert_eq!(app.mode, ViewMode::Grid);
        assert!(!app.fullscreen_shown());
    }

    #[test]
    fn loupe_keys_work_in_full_screen() {
        let (mut app, paths) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowUp);
        assert_zoom(&app, 0.55);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        assert_eq!(app.rating_of(&paths[0]), 3);
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.sel, Some(1));
        app.sync_fullscreen();
        assert!(app.fullscreen_shown());
    }

    #[test]
    fn opening_a_panel_or_the_grid_leaves_full_screen() {
        // Closed, D opens Develop; already open behind the full-screen
        // view, D changes nothing but must still show it.
        for open in [false, true] {
            let (mut app, _) = editor_app();
            app.develop_open = open;
            press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
            press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
            app.sync_fullscreen();
            assert!(!app.fullscreen_shown(), "develop_open {open}");
            assert!(app.develop_page_shown().is_some());
        }

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert!(app.info_open(), "I shows the Info page it was hiding");

        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyG);
        app.sync_fullscreen();
        assert_eq!(app.mode, ViewMode::Grid);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyE);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert!(
            !app.fullscreen_shown(),
            "a new Loupe starts with its chrome"
        );
    }

    #[test]
    fn full_screen_takes_focus_off_the_hidden_develop_page() {
        let (mut app, _) = editor_app();
        app.focus = Region::Develop;
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert_eq!(app.focus, Region::Detail);
        let before = app.current_adjustments();
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.current_adjustments(), before);
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn shift_digit_in_develop_rates_and_advances_without_touching_sliders() {
        let (mut app, paths) = editor_app();
        app.focus = Region::Develop;
        let before = app.current_adjustments();
        press(&mut app, ModifiersState::SHIFT, KeyCode::Digit3);
        assert_eq!(app.rating_of(&paths[0]), 3);
        assert_eq!(app.sel, Some(1), "advanced to the next photo");
        assert_eq!(app.current_adjustments(), before, "no slider moved");
    }

    #[test]
    fn esc_leaves_full_screen_before_anything_behind_it() {
        let (mut app, _) = editor_app();
        app.develop_tab = DevelopTab::Masks;
        assert_eq!(
            app.add_mask(crate::develop::Mask::radial([0.5, 0.5], [0.2, 0.1])),
            Some(0)
        );
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.fullscreen_shown(), "a selected mask kept the view");
        assert_eq!(app.selected_mask(), Some(0));

        let cmd_shift = ModifiersState::SUPER | ModifiersState::SHIFT;
        press(&mut app, cmd_shift, KeyCode::KeyE);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(!app.export_form_open(), "the view hides the form");
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert!(!app.export_running(), "Enter ran a hidden export");
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.fullscreen_shown(), "the export form took Esc");
        assert!(app.export_form_open(), "leaving shows the form again");
    }

    #[test]
    fn a_panel_opened_in_full_screen_keeps_what_it_covers() {
        let cmd_shift = ModifiersState::SUPER | ModifiersState::SHIFT;
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, cmd_shift, KeyCode::KeyE);
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert!(app.export_form_open());
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(
            app.develop_page_shown().is_some(),
            "closing the form shows the Develop page under it"
        );

        let (mut app, _) = editor_app();
        app.side_page = SidePage::Info;
        press(&mut app, cmd_shift, KeyCode::KeyE);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
        app.sync_fullscreen();
        assert!(!app.export_form_open(), "the form covers the page D opened");
        assert!(app.develop_page_shown().is_some(), "Info took D's place");
    }

    #[test]
    fn enter_leaves_focus_on_the_photo_when_develop_is_hidden() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        let before = app.current_adjustments();
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert_eq!(app.focus, Region::Detail);
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.current_adjustments(), before, "a hidden slider moved");
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn esc_closes_a_dialog_over_full_screen_first() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::SUPER, KeyCode::Comma);
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.show_settings);
        assert!(app.fullscreen_shown(), "Esc left the view under Settings");

        press(&mut app, ModifiersState::SHIFT, KeyCode::Slash);
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.show_help);
        assert!(app.fullscreen_shown(), "Esc left the view under Help");
    }

    #[test]
    fn view_loupe_in_full_screen_brings_back_develop() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        app.enter_loupe();
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert!(app.develop_page_shown().is_some());
    }

    #[test]
    fn leaving_full_screen_keeps_focus_as_if_it_never_opened() {
        let (mut app, _) = editor_app();
        app.focus = Region::Develop;
        app.focus_level = FocusLevel::Entered;
        app.develop_focus = 3;
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert_eq!(app.focus, Region::Develop);
        assert_eq!(app.develop_focus, 3, "the Develop cursor went home");

        // D from the view keeps focus where D outside it would.
        let d_focus = |full_screen: bool| {
            let (mut app, _) = editor_app();
            app.focus = Region::Filmstrip;
            app.focus_level = FocusLevel::Entered;
            if full_screen {
                press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
            }
            press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
            app.sync_fullscreen();
            (app.focus, app.focus_level)
        };
        assert_eq!(d_focus(true), d_focus(false));
    }

    #[test]
    fn full_screen_shows_only_the_photo_and_its_keys_open_what_they_name() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyY);
        app.sync_fullscreen();
        assert!(app.fullscreen_shown(), "Y compares inside the view");
        assert!(app.compare());
        press(&mut app, ModifiersState::empty(), KeyCode::KeyY);
        app.sync_fullscreen();
        assert!(app.fullscreen_shown());
        assert!(!app.compare());
        press(&mut app, ModifiersState::empty(), KeyCode::KeyY);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(app.compare(), "leaving keeps Compare");
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(app.compare(), "entering keeps Compare");

        let (mut app, _) = editor_app();
        app.enter_crop();
        assert!(app.cropping());
        let saved = app.current_adjustments();
        // Crop owns the keys, so only the title's button gets here.
        app.toggle_fullscreen();
        assert!(!app.fullscreen_shown(), "Crop keeps the Loupe");
        assert!(app.cropping());
        assert_eq!(app.current_adjustments(), saved, "the draft was saved");

        let (mut app, _) = editor_app();
        app.develop_tab = DevelopTab::Masks;
        press(&mut app, ModifiersState::empty(), KeyCode::KeyM);
        assert!(app.mask_tool().is_some());
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert!(app.mask_tool().is_none());
        assert!(!app.masks_shown(), "mask pins hide");
        press(&mut app, ModifiersState::empty(), KeyCode::KeyM);
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert!(app.mask_tool().is_some(), "M arms the tool it names");

        let (mut app, _) = editor_app();
        let cmd_shift = ModifiersState::SUPER | ModifiersState::SHIFT;
        press(&mut app, cmd_shift, KeyCode::KeyE);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, cmd_shift, KeyCode::KeyE);
        app.sync_fullscreen();
        assert!(!app.fullscreen_shown());
        assert!(
            app.export_form_open(),
            "the hidden form is shown, not closed"
        );
    }

    #[test]
    fn leaving_and_reopening_the_loupe_in_one_batch_ends_full_screen() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyG);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyE);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert!(!app.fullscreen_shown());
    }

    #[test]
    fn leaving_full_screen_gives_focus_back() {
        let (mut app, _) = editor_app();
        app.focus = Region::Filmstrip;
        app.focus_level = FocusLevel::Entered;
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert_eq!(app.focus, Region::Detail);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyF);
        assert_eq!(app.focus, Region::Filmstrip);
        assert_eq!(app.focus_level, FocusLevel::Entered);
    }

    #[test]
    fn up_and_down_zoom_by_ten_percent_in_the_editor() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowUp);
        assert_zoom(&app, 0.55);
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowDown);
        assert_zoom(&app, 0.5);
        assert_eq!(app.sel, Some(0));
    }

    #[test]
    fn space_cycles_fit_then_double_fit_then_one_to_one() {
        let (mut app, _) = editor_app();
        app.source_size = Some((4000, 4000));
        app.fit_to_window();
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert_zoom(&app, 0.25);
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert_zoom(&app, 1.0);
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert!(app.fitted);
        assert_zoom(&app, 0.125);
    }

    #[test]
    fn space_skips_a_stage_that_would_not_change_the_zoom() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert_zoom(&app, 1.0);
        press(&mut app, ModifiersState::empty(), KeyCode::Space);
        assert!(app.fitted, "2x fit is already 100%, so the next press fits");
    }

    #[test]
    fn primary_modifier_zoom_keys() {
        let (mut app, _) = editor_app();
        press(&mut app, CMD, KeyCode::Digit1);
        press(&mut app, CMD, KeyCode::Digit0);
        assert!(app.fitted, "Cmd+1 and Cmd+0 are not zoom keys");

        press(&mut app, CMD, KeyCode::Equal);
        assert_zoom(&app, 0.6);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::Equal);
        assert_zoom(&app, 0.72);
        press(&mut app, CMD, KeyCode::Minus);
        assert_zoom(&app, 0.6);
        assert!(app.selected_label().is_none(), "zoom keys must not label");
        assert_eq!(app.rating_of(&app.selected_path().unwrap()), 0);
    }

    /// A bare-letter view key only acts unmodified, so Alt+G, Cmd+E and
    /// Alt+Y stay free rather than doubling as G, E and Y.
    #[test]
    fn view_letters_ignore_cmd_and_alt() {
        let (mut app, _) = folder_app(2);
        press(&mut app, CMD, KeyCode::KeyE);
        press(&mut app, ModifiersState::ALT, KeyCode::KeyE);
        assert_eq!(app.mode, ViewMode::Grid, "modified E does not open");

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::ALT, KeyCode::KeyY);
        assert!(!app.compare, "Alt+Y does not compare");
        press(&mut app, ModifiersState::ALT, KeyCode::KeyG);
        assert_eq!(app.mode, ViewMode::Loupe, "Alt+G does not leave");
        press(&mut app, ModifiersState::empty(), KeyCode::KeyG);
        assert_eq!(app.mode, ViewMode::Grid);
    }

    #[test]
    fn cmd_brackets_rotate_and_bare_brackets_do_not() {
        let (mut app, paths) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::BracketRight);
        assert_eq!(app.rotations.get(&paths[0]), None);
        press(&mut app, CMD, KeyCode::BracketRight);
        assert_eq!(app.rotations.get(&paths[0]), Some(&1));
        press(&mut app, CMD, KeyCode::BracketLeft);
        press(&mut app, CMD, KeyCode::BracketLeft);
        assert_eq!(app.rotations.get(&paths[0]), Some(&3));
    }

    #[test]
    fn q_arms_touch_up_on_the_masks_tab_and_q_again_disarms() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        assert!(app.touchup_active());
        assert_eq!(app.develop_tab(), DevelopTab::Masks);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        assert!(!app.touchup_active());
        assert_eq!(app.develop_tab(), DevelopTab::Masks);
    }

    #[test]
    fn k_opens_masks_without_arming_touch_up() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyK);
        assert_eq!(app.develop_tab(), DevelopTab::Masks);
        assert!(!app.touchup_active());
    }

    #[test]
    fn tool_keys_leave_touch_up_for_their_tool() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyK);
        assert!(app.brush_armed(), "K arms the Brush from Touch Up");
        assert!(app.masks_shown());

        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyM);
        assert_eq!(app.mask_tool(), Some(super::super::masks::MaskKind::Linear));

        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyR);
        assert!(app.crop_rect().is_some(), "R opens Crop from Touch Up");
    }

    #[test]
    fn brackets_size_the_brush_while_touch_up_is_armed_and_rotate_after() {
        let (mut app, paths) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        let start = app.touchup_radius();
        press(&mut app, ModifiersState::empty(), KeyCode::BracketRight);
        let grown = app.touchup_radius();
        assert!(grown > start, "{grown} > {start}");
        press(&mut app, ModifiersState::empty(), KeyCode::BracketLeft);
        assert!(app.touchup_radius() < grown);
        assert_eq!(
            app.rotations.get(&paths[0]),
            None,
            "no rotation while armed"
        );

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        press(&mut app, CMD, KeyCode::BracketRight);
        assert_eq!(app.rotations.get(&paths[0]), Some(&1));
    }

    #[test]
    fn shift_brackets_move_the_feather_within_its_range() {
        let (mut app, paths) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);
        let radius = app.touchup_radius();
        assert_eq!(app.touchup_feather(), 1.0);
        press(&mut app, ModifiersState::SHIFT, KeyCode::BracketRight);
        assert_eq!(app.touchup_feather(), 1.0, "clamps at 1.0");
        press(&mut app, ModifiersState::SHIFT, KeyCode::BracketLeft);
        assert!((app.touchup_feather() - 0.9).abs() < 1e-5);
        for _ in 0..20 {
            press(&mut app, ModifiersState::SHIFT, KeyCode::BracketLeft);
        }
        assert_eq!(app.touchup_feather(), TOUCHUP_MIN_FEATHER);
        assert_eq!(app.touchup_radius(), radius, "feather keys leave the size");
        assert_eq!(app.rotations.get(&paths[0]), None);
    }

    #[test]
    fn o_shows_the_subject_overlay_and_shift_o_swaps_subject_and_background() {
        let (mut app, _) = editor_app();
        let supported = App::selection_supported();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyO);
        assert_eq!(app.selection_on(), supported);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyO);
        assert!(!app.selection_on());

        press(&mut app, ModifiersState::SHIFT, KeyCode::KeyO);
        assert_eq!(
            (app.selection_on(), app.selection_inverted()),
            (supported, supported),
            "Shift+O shows the overlay on the background"
        );
    }

    #[test]
    fn in_touch_up_o_hides_the_spots_and_shift_o_steps_through_them() {
        let (mut app, _) = editor_app();
        let spot = |u: f32| crate::develop::TouchUp {
            center: [u, 0.5],
            radius: 0.02,
            source: [u, 0.3],
            feather: 1.0,
            delta: [0.0; 3],
            opacity: 1.0,
        };
        app.apply_touchups(vec![spot(0.2), spot(0.5), spot(0.8)]);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyQ);

        press(&mut app, ModifiersState::empty(), KeyCode::KeyO);
        assert!(!app.touchup_spots_shown());
        assert!(
            !app.selection_on(),
            "O leaves the subject overlay alone in Touch Up"
        );
        press(&mut app, ModifiersState::empty(), KeyCode::KeyO);
        assert!(app.touchup_spots_shown());

        press(&mut app, ModifiersState::empty(), KeyCode::KeyO);
        let mut picked = Vec::new();
        for _ in 0..4 {
            press(&mut app, ModifiersState::SHIFT, KeyCode::KeyO);
            picked.push(app.touchup_selected());
        }
        assert_eq!(
            picked,
            [Some(0), Some(1), Some(2), Some(0)],
            "wraps after the last"
        );
        assert!(app.touchup_spots_shown(), "stepping shows the spots again");
    }

    #[test]
    fn six_to_nine_toggle_labels_and_keep_the_rating() {
        use crate::sidecar::ColorLabel;
        let (mut app, _) = folder_app(1);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        for (code, label) in [
            (KeyCode::Digit6, ColorLabel::Red),
            (KeyCode::Digit7, ColorLabel::Yellow),
            (KeyCode::Digit8, ColorLabel::Green),
            (KeyCode::Numpad9, ColorLabel::Blue),
        ] {
            press(&mut app, ModifiersState::empty(), code);
            assert_eq!(app.selected_label(), Some(label), "{code:?}");
            assert_eq!(app.selected_rating(), 3, "{code:?} keeps the rating");
        }
        press(&mut app, ModifiersState::empty(), KeyCode::Digit9);
        assert_eq!(app.selected_label(), None, "the same key again clears it");
        app.set_rating(9);
        assert_eq!(app.selected_rating(), 3, "set_rating ignores 9");
    }

    #[test]
    fn a_label_key_labels_every_selected_photo_then_clears_them() {
        use crate::sidecar::ColorLabel;
        let (mut app, _) = folder_app(3);
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit8);
        assert!((0..3).all(|i| app.label_at(i) == Some(ColorLabel::Green)));
        press(&mut app, ModifiersState::empty(), KeyCode::Digit8);
        assert!((0..3).all(|i| app.label_at(i).is_none()));
    }

    #[test]
    fn shift_digit_rates_and_moves_to_the_next_photo() {
        let (mut app, paths) = folder_app(3);
        press(&mut app, ModifiersState::SHIFT, KeyCode::Digit2);
        assert_eq!(app.rating_of(&paths[0]), 2);
        assert_eq!(app.sel, Some(1), "moved on");
        assert!(app.filter.is_none(), "Shift+digit does not filter");

        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, ModifiersState::SHIFT, KeyCode::Digit4);
        assert!(paths.iter().all(|p| app.rating_of(p) == 4));
        assert_eq!(app.selection_count(), 3, "a multi-selection stays put");
    }

    #[test]
    fn p_x_and_u_flag_and_backquote_toggles_pick() {
        let (mut app, paths) = folder_app(3);
        app.set_flag_filter(crate::navigation::FlagSet::ALL);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyP);
        assert_eq!(app.flag_of(&paths[0]), Some(Flag::Pick));
        press(&mut app, ModifiersState::empty(), KeyCode::KeyX);
        assert_eq!(app.flag_of(&paths[0]), Some(Flag::Reject));
        assert!(!app.export_form_open(), "X no longer exports");
        press(&mut app, ModifiersState::empty(), KeyCode::KeyU);
        assert_eq!(app.flag_of(&paths[0]), None);

        press(&mut app, ModifiersState::empty(), KeyCode::Backquote);
        assert_eq!(app.flag_of(&paths[0]), Some(Flag::Pick));
        press(&mut app, ModifiersState::empty(), KeyCode::Backquote);
        assert_eq!(app.flag_of(&paths[0]), None);

        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyX);
        assert!(
            paths.iter().all(|p| app.flag_of(p) == Some(Flag::Reject)),
            "a flag key marks the whole selection"
        );
        assert!(!app.confirm_open());
    }

    #[test]
    fn d_opens_the_adjustments_for_the_photo_under_the_cursor() {
        let (mut app, paths) = folder_app(2);
        app.sel = Some(1);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.want.as_ref(), Some(&paths[1]));
        assert_eq!(app.rail_lit(), Some(RailItem::Develop(DevelopTab::Sliders)));
        press(&mut app, ModifiersState::empty(), KeyCode::KeyD);
        assert_eq!(
            app.rail_lit(),
            Some(RailItem::Develop(DevelopTab::Sliders)),
            "a second D keeps them open"
        );
    }

    #[test]
    fn c_compares_the_stack_under_the_cursor_and_nothing_else() {
        let (mut app, _) = folder_app(4);
        group_photos(&mut app, &[1, 2], 1);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyC);
        assert_eq!(app.mode, ViewMode::Grid, "C on a single photo does nothing");

        app.sel = Some(1);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyC);
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.rail_lit(), Some(RailItem::GroupCompare));
    }

    #[test]
    fn cmd_d_deselects_everything() {
        let (mut app, _) = folder_app(3);
        press(&mut app, CMD, KeyCode::KeyA);
        assert_eq!(app.selection_count(), 3);
        press(&mut app, CMD, KeyCode::KeyD);
        assert_eq!(app.selection_count(), 0);
        assert_eq!(app.mode, ViewMode::Grid, "Cmd+D is not D");
    }

    #[test]
    fn cmd_z_undoes_and_cmd_shift_z_redoes() {
        let (mut app, paths) = folder_app(1);
        app.select_single(0);
        app.run(
            Command::parse(r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#).unwrap(),
        )
        .unwrap();
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyZ);
        assert_eq!(
            app.folder_store.adjustments(&paths[0]).exposure,
            1.0,
            "nothing to redo yet"
        );
        press(&mut app, CMD, KeyCode::KeyZ);
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 0.0);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyZ);
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 1.0);
    }

    #[test]
    fn the_header_buttons_undo_and_redo_as_the_keys_do() {
        let (mut app, paths) = folder_app(1);
        app.select_single(0);
        assert!(!app.undo_available() && !app.redo_available());
        app.run(
            Command::parse(r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#).unwrap(),
        )
        .unwrap();
        assert!(app.undo_available() && !app.redo_available());

        app.apply_ui_actions(vec![ui::UiAction::Undo]);
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 0.0);
        assert!(!app.undo_available() && app.redo_available());
        app.apply_ui_actions(vec![ui::UiAction::Redo]);
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 1.0);
        assert!(
            app.modifiers.is_empty(),
            "the press leaves the held keys alone"
        );
    }

    #[test]
    fn z_cycles_the_zoom_like_space() {
        let (mut app, _) = editor_app();
        assert!(app.fitted);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyZ);
        assert!(!app.fitted);
    }

    #[test]
    fn cmd_shift_v_pastes_the_copied_adjustment() {
        let (mut app, _) = folder_app(2);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        assert!(app.copy_dialog().is_some(), "copy asks what to carry");
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        assert_eq!(app.rating_of(&app.action_paths()[0]), 0, "keys wait");
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert!(app.copy_dialog().is_none() && app.has_copied_settings());
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyV);
        assert!(app.confirm_open(), "pasting onto the selection asks first");
    }

    /// Paste carries only the items ticked in Copy Settings, and Copy
    /// Adjustment keeps leaving an unticked one out.
    #[test]
    fn an_unticked_item_stays_out_of_every_copy_until_ticked() {
        use crate::develop::copy::{CopyItem, CopyItems};
        let (mut app, paths) = folder_app(2);
        let source = crate::develop::Adjustments {
            temp: 30.0,
            tint: 12.0,
            exposure: 1.0,
            ..Default::default()
        };
        app.edits.insert(paths[0].clone(), source);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        app.set_copy_items(CopyItems::LOOK.with(CopyItem::Tint, false));
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        app.copied_settings = None;
        app.quick_copy_settings();
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyV);
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        let pasted = app.folder_store.adjustments(&paths[1]);
        assert_eq!(
            (pasted.exposure, pasted.temp, pasted.tint),
            (1.0, 30.0, 0.0)
        );
        app.sel = Some(0);
        app.selected.clear();
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        assert_eq!(
            app.copy_dialog(),
            Some(CopyItems::LOOK.with(CopyItem::Tint, false))
        );
    }

    /// A ticked crop copies once, then Copy Settings opens with it off and
    /// Copy Adjustment leaves it out.
    #[test]
    fn crop_is_chosen_afresh_for_each_copy() {
        use crate::develop::copy::{CopyItem, CopyItems};
        let (mut app, paths) = folder_app(2);
        app.sel = Some(0);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        let with_crop = CopyItems::LOOK.with(CopyItem::Crop, true);
        app.set_copy_items(with_crop);
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert_eq!(
            app.copied_settings.as_ref().map(|c| c.items),
            Some(with_crop)
        );
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        assert_eq!(app.copy_dialog(), Some(CopyItems::LOOK));
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        app.quick_copy_settings();
        assert_eq!(
            app.copied_settings
                .as_ref()
                .map(|c| (c.path.clone(), c.items)),
            Some((paths[0].clone(), CopyItems::LOOK))
        );
    }

    /// Touch Up pastes the source's spots onto each photo, and one undo
    /// takes them back off.
    #[test]
    fn pasted_touch_ups_land_on_each_photo_and_undo_together() {
        use crate::develop::copy::{CopyItem, CopyItems};
        let (mut app, paths) = folder_app(3);
        let spot = crate::develop::TouchUp {
            center: [0.3, 0.4],
            radius: 0.05,
            source: [0.5, 0.4],
            feather: 0.5,
            delta: [0.0; 3],
            opacity: 1.0,
        };
        app.touchups.insert(paths[0].clone(), vec![spot]);
        app.sel = Some(0);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
        app.set_copy_items(CopyItems::NONE.with(CopyItem::TouchUp, true));
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        press(&mut app, CMD, KeyCode::KeyA);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyV);
        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        for path in &paths[1..] {
            assert_eq!(app.touchups.get(path), Some(&vec![spot]));
            assert_eq!(app.folder_store.touchups(path), vec![spot]);
        }
        app.save_edit_unless_dragging();
        assert_eq!(app.undo_edit(), 2, "one step holds both photos");
        for path in &paths[1..] {
            assert_eq!(app.touchups.get(path), None);
            assert!(app.folder_store.touchups(path).is_empty());
        }
    }

    /// Masks paste only when ticked, which they aren't by default.
    #[test]
    fn paste_carries_masks_only_when_ticked() {
        use crate::develop::copy::{CopyItem, CopyItems};
        let (mut app, paths) = folder_app(2);
        let mask = crate::develop::Mask::radial([0.4, 0.5], [0.2, 0.2]);
        app.masks.insert(paths[0].clone(), vec![mask.clone()]);
        for (items, want) in [
            (CopyItems::LOOK, vec![]),
            (CopyItems::LOOK.with(CopyItem::Masks, true), vec![mask]),
        ] {
            app.sel = Some(0);
            app.selected.clear();
            press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyC);
            app.set_copy_items(items);
            press(&mut app, ModifiersState::empty(), KeyCode::Enter);
            press(&mut app, CMD, KeyCode::KeyA);
            press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyV);
            press(&mut app, ModifiersState::empty(), KeyCode::Enter);
            assert_eq!(app.folder_store.masks(&paths[1]), want, "{items:?}");
        }
    }

    /// M and Shift+M arm Lightroom's Linear and Radial gradients, Esc puts
    /// the tool down, and Delete with a mask picked removes the mask, not
    /// the photo.
    #[test]
    fn mask_keys_arm_the_tools_and_delete_removes_the_mask() {
        use crate::app::MaskKind;
        let (mut app, paths) = folder_app(2);
        app.sel = Some(0);
        press(&mut app, ModifiersState::empty(), KeyCode::KeyM);
        assert_eq!(app.mask_tool(), Some(MaskKind::Linear));
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.develop_tab(), DevelopTab::Masks);
        press(&mut app, ModifiersState::SHIFT, KeyCode::KeyM);
        assert_eq!(app.mask_tool(), Some(MaskKind::Radial));
        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert_eq!(app.mask_tool(), None);

        app.shown = Shown::Preview(paths[0].clone(), 1024, 1024);
        app.add_mask(crate::develop::Mask::radial([0.5, 0.5], [0.1, 0.1]));
        assert_eq!(app.selected_mask(), Some(0));
        press(&mut app, ModifiersState::empty(), KeyCode::Delete);
        assert!(app.current_masks().is_empty());
        assert!(!app.confirm_open(), "the photo stays");
        assert!(paths[0].exists());
    }

    #[test]
    fn arrows_stay_out_of_navigation_while_a_text_field_has_focus() {
        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(app.sel, Some(1));
        assert!(
            app.nav_key_should_fall_through(),
            "with nothing focused, an arrow egui consumed still navigates"
        );

        // The first frame asks for focus; egui reports it from the second on.
        let mut text = String::from("Golden");
        for _ in 0..2 {
            let _ = app.egui_ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.add(egui::TextEdit::singleline(&mut text))
                    .request_focus();
            });
        }
        assert!(
            !app.nav_key_should_fall_through(),
            "Left must move the caret, not step to the previous photo"
        );

        // What `main.rs` does with the guard for a key egui consumed.
        if app.nav_key_should_fall_through() {
            app.handle_key(KeyCode::ArrowLeft);
        }
        assert_eq!(app.sel, Some(1), "the shown photo did not change");
    }

    /// Catches a tool key that starts its tool behind the Presets or Info
    /// page, where its controls can't be seen.
    #[test]
    fn a_develop_tool_key_brings_its_page_in_front_of_presets_and_info() {
        for page in [crate::app::SidePage::Presets, crate::app::SidePage::Info] {
            for (key, tab) in [
                (KeyCode::KeyR, DevelopTab::Crop),
                (KeyCode::KeyK, DevelopTab::Masks),
                (KeyCode::KeyQ, DevelopTab::Masks),
                (KeyCode::KeyM, DevelopTab::Masks),
            ] {
                let (mut app, _) = editor_app();
                app.side_page = page;
                assert_eq!(app.develop_page_shown(), None, "{page:?} hides Develop");

                press(&mut app, ModifiersState::empty(), key);

                assert_eq!(
                    app.develop_page_shown(),
                    Some(tab),
                    "{key:?} from {page:?} shows its page"
                );
            }
        }
    }

    #[test]
    fn the_save_preset_shortcut_opens_the_name_prompt() {
        let (mut app, _) = editor_app();
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyN);
        assert!(
            app.preset_name_edit().is_some(),
            "Cmd+Shift+N opens the prompt"
        );

        // The guard: while the prompt is open a stray key must not flag or
        // re-rate behind it.
        press(&mut app, ModifiersState::empty(), KeyCode::KeyX);
        press(&mut app, ModifiersState::empty(), KeyCode::Digit3);
        assert!(app.preset_name_edit().is_some(), "the prompt is still open");

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(app.preset_name_edit().is_none(), "Escape closes it");
    }

    /// Escape and Enter belong to the form while it is open. Without the
    /// guard, Escape would back the Grid out to Folders and drop the selection
    /// being exported, and Enter would open the Loupe.
    #[test]
    fn cmd_shift_e_opens_the_export_form_and_it_owns_escape_and_enter() {
        let (mut app, _) = folder_app(2);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyE);
        assert!(app.export_form_open(), "Cmd+Shift+E opens the form");

        press(&mut app, ModifiersState::empty(), KeyCode::Enter);
        assert_eq!(app.mode, ViewMode::Grid, "Enter did not open the Loupe");

        press(&mut app, ModifiersState::empty(), KeyCode::Escape);
        assert!(!app.export_form_open(), "Escape closes the form");
        assert_eq!(app.focus, Region::Grid, "and only the form");
        assert_eq!(app.sel, Some(0), "the selection survives");

        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyE);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyE);
        assert!(!app.export_form_open(), "Cmd+Shift+E again closes it");
    }

    #[test]
    fn a_focused_slider_still_lets_arrows_navigate() {
        let (app, _) = editor_app();
        let mut v = 0.5f32;
        for _ in 0..2 {
            let _ = app.egui_ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.add(egui::Slider::new(&mut v, 0.0..=1.0)).request_focus();
            });
        }
        assert!(
            app.nav_key_should_fall_through(),
            "egui parks focus on a slider after a drag; arrows must still step photos"
        );
    }

    #[test]
    fn modified_scroll_pans_or_zooms() {
        let (mut app, _) = editor_app();
        app.reset_100();
        let pan = app.pan;

        app.modifiers = ModifiersState::SHIFT;
        app.on_scroll(0.0, 30.0);
        assert_eq!(
            app.pan,
            (pan.0 + 30.0, pan.1),
            "Shift+scroll pans horizontally"
        );
        assert_zoom(&app, 1.0);

        app.modifiers = ModifiersState::ALT;
        app.on_scroll(0.0, 30.0);
        assert_eq!(
            app.pan,
            (pan.0 + 30.0, pan.1 + 30.0),
            "Alt+scroll pans vertically"
        );

        app.modifiers = ModifiersState::SHIFT | ModifiersState::ALT;
        app.on_scroll(0.0, 30.0);
        assert!(app.zoom() > 1.0, "Shift+Alt+scroll zooms");
    }

    #[test]
    fn i_toggles_the_info_page_in_the_library_and_the_editor() {
        let (mut app, _) = folder_app(2);
        assert!(!app.info_open());
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert_eq!(app.rail_lit(), Some(RailItem::Info));
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert!(!app.info_open());

        press(&mut app, CMD, KeyCode::KeyI);
        press(&mut app, ModifiersState::ALT, KeyCode::KeyI);
        assert!(!app.info_open(), "modified I is not the toggle");

        let (mut app, _) = editor_app();
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert_eq!(app.rail_lit(), Some(RailItem::Info));
        assert_eq!(app.develop_page_shown(), None, "Info takes Develop's place");
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert_eq!(app.rail_lit(), None, "and closing it hides the panel");

        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyE);
        assert_eq!(
            app.rail_lit(),
            Some(RailItem::Export),
            "Export replaces Info"
        );
        assert!(!app.info_open());
    }

    #[test]
    fn the_grid_rail_edits_the_selection_without_the_loupe_pages() {
        let (mut app, _) = folder_app(2);
        assert_eq!(app.rail_lit(), None, "the Grid opens with no page");
        app.click_rail(RailItem::Develop(DevelopTab::Masks));
        app.click_rail(RailItem::GroupCompare);
        assert_eq!(
            app.rail_lit(),
            None,
            "Clean up and Compare stay in the Loupe"
        );

        assert!(!app.grid_develop_needs_load(), "Info and Export don't load");
        app.click_rail(RailItem::Develop(DevelopTab::Sliders));
        assert_eq!(app.develop_page_shown(), Some(DevelopTab::Sliders));
        assert!(app.grid_develop_needs_load(), "Develop loads the selection");
        app.load_selected();
        assert!(!app.grid_develop_needs_load());
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert!(app.grid_develop_needs_load(), "and follows it");

        app.enter_loupe();
        app.set_develop_tab(DevelopTab::Masks);
        app.enter_grid();
        assert_eq!(
            app.develop_page_shown(),
            Some(DevelopTab::Sliders),
            "leaving the Loupe brings Develop back on Sliders"
        );
    }

    #[test]
    fn the_loupe_draws_no_folders_panel() {
        use crate::app::test_support::settled;
        use crate::i18n::t;

        let (mut app, _) = editor_app();
        let painted = settled(&mut app);
        assert!(!painted.has(t().metadata_title), "{:?}", painted.texts());
        for _ in 0..4 {
            press(&mut app, ModifiersState::empty(), KeyCode::F6);
            assert_ne!(app.focus, Region::Folders, "F6 skips the hidden tree");
        }

        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert!(settled(&mut app).has(t().metadata_title));
    }

    #[test]
    fn the_grid_reads_metadata_only_while_the_info_page_shows_it() {
        let (mut app, paths) = folder_app(2);
        assert_eq!(
            app.metadata_to_read(),
            None,
            "the folder tree shows no metadata"
        );
        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        assert_eq!(app.metadata_to_read(), Some(paths[0].clone()));

        app.on_exif_info(vec![(paths[0].clone(), Default::default())]);
        assert_eq!(
            app.metadata_to_read(),
            None,
            "a cached photo is not read again"
        );

        press(&mut app, ModifiersState::empty(), KeyCode::KeyI);
        app.enter_loupe();
        press(&mut app, ModifiersState::empty(), KeyCode::ArrowRight);
        assert_eq!(
            app.metadata_to_read(),
            Some(paths[1].clone()),
            "the Loupe's info bar reads either way"
        );
    }

    #[test]
    fn image_overflows_only_when_zoomed_past_the_window() {
        let (mut app, _) = editor_app();
        app.fit_to_window();
        assert!(!app.image_overflows(), "a fitted image has nothing to pan");
        app.zoom_by(3.0);
        assert!(app.image_overflows(), "3x fit is larger than the window");
    }

    #[test]
    fn the_wheel_does_not_zoom_while_touch_up_is_armed() {
        let (mut app, _) = editor_app();
        app.set_develop_tab(DevelopTab::Masks);
        app.tool = LoupeTool::TouchUp;
        app.on_scroll(0.0, 120.0);
        assert_zoom(&app, 0.5);

        app.tool = LoupeTool::None;
        app.on_scroll(0.0, 120.0);
        assert!(
            app.zoom() > 0.5,
            "the wheel zooms again once Touch Up is off"
        );
    }

    #[test]
    fn shift_wheel_does_not_pan_while_touch_up_is_armed() {
        let (mut app, _) = editor_app();
        app.set_develop_tab(DevelopTab::Masks);
        app.tool = LoupeTool::TouchUp;
        app.modifiers = ModifiersState::SHIFT;
        app.on_scroll(0.0, 120.0);
        assert_eq!(app.pan, (0.0, 0.0), "Shift+wheel feathers instead");

        app.tool = LoupeTool::None;
        app.on_scroll(0.0, 120.0);
        assert_ne!(app.pan, (0.0, 0.0), "Shift+wheel pans once Touch Up is off");
    }

    #[test]
    fn a_folded_section_drops_out_of_the_slider_cursors_walk() {
        use crate::develop::{Section, SliderId, SLIDERS};
        let at = |id: SliderId| SLIDERS.iter().position(|s| s.id == id).unwrap();
        let (mut app, _) = editor_app();
        app.develop_focus = at(SliderId::Contrast);
        app.toggle_section(Section::Tone);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Texture),
            "a cursor in the folded section moves to the next row that shows"
        );
        app.develop_move(-1);
        assert_eq!(app.develop_focus, at(SliderId::Tint), "Tone is skipped");
        app.toggle_section(Section::Tone);
        app.develop_move(1);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Exposure),
            "Tone shows again"
        );
    }

    /// Catches a cursor that lands on a Color Mixer row the panel hides.
    #[test]
    fn the_slider_cursor_walks_only_the_rows_that_show() {
        use crate::develop::{Band, ColorAxis, SliderId, Zone, SLIDERS};
        let at = |id: SliderId| SLIDERS.iter().position(|s| s.id == id).unwrap();
        let (mut app, _) = editor_app();
        app.develop_focus = at(SliderId::Saturation);
        app.develop_move(1);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Mix(ColorAxis::Hue, Band::Red))
        );
        app.develop_move(8);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Grade(Zone::Shadows, ColorAxis::Hue))
        );
        app.develop_move(5);
        assert_eq!(app.develop_focus, at(SliderId::SharpenAmount));
        app.develop_move(-3);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Grade(Zone::Shadows, ColorAxis::Luminance))
        );
        app.set_grade_zone(Zone::Global);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Grade(Zone::Global, ColorAxis::Luminance)),
            "the cursor keeps its slider on the new wheel"
        );
        app.develop_move(-3);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Mix(ColorAxis::Hue, Band::Magenta))
        );

        app.set_mixer_axis(ColorAxis::Luminance);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Mix(ColorAxis::Luminance, Band::Magenta)),
            "the cursor keeps its band on the new axis"
        );

        app.apply_adjustments(Adjustments {
            saturation: -100.0,
            ..Default::default()
        });
        let before = app.current_adjustments();
        app.develop_adjust(1);
        assert_eq!(
            app.current_adjustments(),
            before,
            "the first nudge on a hidden row only moves the cursor"
        );
        assert_eq!(app.develop_focus, at(SliderId::Gray(Band::Red)));
        app.develop_adjust(1);
        assert_eq!(app.current_adjustments().gray_mix.red, 1.0);
        app.develop_focus = at(SliderId::Saturation);
        app.develop_move(1);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Gray(Band::Red)),
            "a monochrome photo swaps the mixer for the B&W mix"
        );
        app.develop_move(8);
        assert_eq!(
            app.develop_focus,
            at(SliderId::Grade(Zone::Global, ColorAxis::Hue))
        );
    }

    #[test]
    fn keyboard_slider_steps_bring_the_sliders_tab_forward() {
        let (mut app, _) = editor_app();
        app.set_develop_tab(DevelopTab::Masks);
        app.develop_move(1);
        assert_eq!(app.develop_tab(), DevelopTab::Sliders);
    }

    fn group_shapes(app: &App) -> Vec<(Vec<String>, Option<String>)> {
        let groups = app.folder_store.groups().expect("groups loaded");
        groups
            .iter()
            .map(|(_, g)| {
                let s = |n: &std::ffi::OsString| n.to_string_lossy().into_owned();
                (g.members().iter().map(s).collect(), g.rep().map(s))
            })
            .collect()
    }

    fn shape(members: &[&str], rep: Option<&str>) -> (Vec<String>, Option<String>) {
        (
            members.iter().map(|m| m.to_string()).collect(),
            rep.map(str::to_string),
        )
    }

    #[test]
    fn cmd_g_with_one_cell_does_nothing() {
        let (mut app, _) = folder_app(4);
        press(&mut app, CMD, KeyCode::KeyG);
        assert!(group_shapes(&app).is_empty());
        assert_eq!(app.visible, vec![0, 1, 2, 3]);
        assert_eq!(app.mode, ViewMode::Grid);
    }

    #[test]
    fn cmd_g_in_the_loupe_stays_in_the_loupe() {
        let (mut app, _) = folder_app(3);
        app.enter_loupe();
        press(&mut app, CMD, KeyCode::KeyG);
        assert_eq!(app.mode, ViewMode::Loupe);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyG);
        assert_eq!(app.mode, ViewMode::Loupe);
    }

    #[test]
    fn cmd_g_over_a_group_and_two_singles_changes_nothing() {
        let (mut app, _) = folder_app(6);
        group_photos(&mut app, &[1, 2, 3], 2);
        assert_eq!(app.visible, vec![0, 2, 4, 5]);
        app.selected = BTreeSet::from([0, 1, 2]);
        app.sel = Some(1);
        press(&mut app, CMD, KeyCode::KeyG);
        assert_eq!(
            group_shapes(&app),
            vec![shape(&["1.jpg", "2.jpg", "3.jpg"], Some("2.jpg"))]
        );
        assert_eq!(app.visible, vec![0, 2, 4, 5]);
    }

    #[test]
    fn cmd_g_stacks_with_no_representative_and_selects_the_new_cell() {
        let (mut app, _) = folder_app(5);
        app.selected = BTreeSet::from([1, 2, 3]);
        app.sel = Some(3);
        press(&mut app, CMD, KeyCode::KeyG);
        assert_eq!(
            group_shapes(&app),
            vec![shape(&["1.jpg", "2.jpg", "3.jpg"], None)]
        );
        assert_eq!(app.visible, vec![0, 1, 4], "the first member is the cover");
        assert_eq!(app.selected, BTreeSet::from([1]));
        assert_eq!(app.sel, Some(1));
    }

    #[test]
    fn cmd_shift_g_restores_every_member_to_the_grid() {
        let (mut app, _) = folder_app(5);
        group_photos(&mut app, &[1, 2, 3], 2);
        app.selected = BTreeSet::from([0, 1]);
        app.sel = Some(0);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyG);
        assert!(group_shapes(&app).is_empty());
        assert_eq!(app.visible, vec![0, 1, 2, 3, 4]);
        assert_eq!(app.selected, BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(app.sel, Some(2), "the old cover is the cursor");
    }

    #[test]
    fn ungroup_then_group_restores_the_same_members() {
        let (mut app, _) = folder_app(5);
        group_photos(&mut app, &[1, 2, 3], 3);
        app.select_single(1);
        press(&mut app, CMD | ModifiersState::SHIFT, KeyCode::KeyG);
        press(&mut app, CMD, KeyCode::KeyG);
        assert_eq!(
            group_shapes(&app),
            vec![shape(&["1.jpg", "2.jpg", "3.jpg"], None)]
        );
        assert_eq!(app.visible, vec![0, 1, 4]);
    }

    #[test]
    fn cmd_g_while_groups_load_changes_nothing() {
        let (mut app, paths) = folder_app(3);
        let dir = paths[0].parent().unwrap().to_path_buf();
        app.load_playlist(Playlist::from_dir(&dir), dir.clone());
        app.mode = ViewMode::Grid;
        app.selected = BTreeSet::from([0, 1]);
        app.sel = Some(0);
        press(&mut app, CMD, KeyCode::KeyG);
        // Natively the folder takes no edit until its records land.
        assert_eq!(app.status_text(), Some(crate::i18n::t().folder_opening));
        assert_eq!(app.visible, vec![0, 1, 2]);
        crate::app::test_support::wait_for_folder_store(&mut app);
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        assert!(group_shapes(&app).is_empty());
        assert!(!dir.join(".lightphotos").join("groups").exists());
    }
}
