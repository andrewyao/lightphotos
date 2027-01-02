// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Assistant panel: the chat, what it asks the user to allow, and the
//! message box. It is a panel of its own, not a page of the rail, so the
//! sliders stay in view while the agent moves them. `app/assistant.rs` holds
//! what it shows.
//!
//! Nothing here animates. A blinking cursor or a spinner asks for frames
//! without end, and the agent's `wait` and `screenshot` answer only once the
//! app has none left to draw.

use super::form::{Button, Role};
use super::*;
use crate::agent::{AgentError, ToolCall, ToolStatus};
use crate::app::agent::HeldWhat;
use crate::app::assistant::{Blocked, Line, Phase};

const MESSAGE_ROWS: usize = 3;

pub(super) fn draw_assistant_panel(ui: &mut egui::Ui, app: &mut App, out: &mut FrameOutput) {
    let panel = egui::Panel::right("assistant")
        .resizable(true)
        .default_size(320.0)
        .show_inside(ui, |ui| {
            let t = t();
            form::page_heading(ui, t.assistant, |ui| {
                let new_chat = Button::new(t.assistant_new_chat, Role::Cancel);
                if form::compact_button(ui, &new_chat).clicked() {
                    push(out, AssistantAction::NewChat);
                }
            });
            if let Some(why) = app.assistant_blocked() {
                form::page(ui, |ui| blocked(ui, why, out));
                return;
            }
            egui::Panel::bottom("assistant_message")
                .frame(egui::Frame::NONE)
                .show_separator_line(false)
                .show_inside(ui, |ui| {
                    form::page_footer(ui, |ui| message_box(ui, app, out));
                });
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| form::page(ui, |ui| transcript(ui, app, out)));
        });
    app.assistant.left_edge = Some(panel.response.rect.left());
}

fn push(out: &mut FrameOutput, action: AssistantAction) {
    out.actions.push(UiAction::Assistant(action));
}

/// What to fix before a chat can start.
fn blocked(ui: &mut egui::Ui, why: Blocked, out: &mut FrameOutput) {
    let t = t();
    ui.label(match why {
        Blocked::Helper => t.assistant_no_helper,
        Blocked::OpenCode => t.assistant_no_opencode,
        Blocked::Folder => t.assistant_no_folder,
    });
    if why != Blocked::OpenCode {
        return;
    }
    ui.add_space(font_size::px(ui.style(), 8.0));
    ui.horizontal_wrapped(|ui| {
        if form::button(ui, &Button::new(t.assistant_get_opencode, Role::Primary)).clicked() {
            push(out, AssistantAction::GetOpenCode);
        }
        if form::button(ui, &Button::new(t.assistant_check_again, Role::Cancel)).clicked() {
            push(out, AssistantAction::Retry);
        }
    });
}

fn transcript(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let assistant = &app.assistant;
    let phase = assistant.phase();
    ui.spacing_mut().item_spacing.y = font_size::px(ui.style(), 8.0);
    if assistant.lines().is_empty() && phase == Phase::Idle {
        ui.weak(t.assistant_examples);
    }
    for entry in assistant.lines() {
        line(ui, entry);
    }
    if let Some(what) = assistant.asking() {
        ask(ui, what, out);
    }
    match &phase {
        Phase::Starting => _ = ui.weak(t.assistant_starting),
        Phase::Running => _ = ui.weak(t.assistant_working),
        Phase::Idle if assistant.models().is_empty() => problem(ui, t.assistant_no_models),
        Phase::Idle => {}
        Phase::Failed(why) => problem(ui, &failure(why)),
    }
}

fn line(ui: &mut egui::Ui, line: &Line) {
    match line {
        Line::User(text) => {
            let colors = theme::colors(ui.ctx());
            let margin = font_size::px(ui.style(), 8.0) as i8;
            egui::Frame::NONE
                .fill(colors.toolbar)
                .corner_radius(6.0)
                .inner_margin(margin)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    words(ui, egui::RichText::new(text));
                });
        }
        Line::Reply { text, .. } => words(ui, egui::RichText::new(text.trim())),
        Line::Tool(call) => {
            let step = tool_text(call);
            match call.status {
                ToolStatus::Running => _ = ui.weak(format!("{step}\u{2026}")),
                ToolStatus::Done => _ = ui.weak(step),
                ToolStatus::Failed => {
                    form::error(ui, &t().assistant_step_failed.replace("{step}", &step))
                }
            }
        }
        Line::Note(text) => _ = ui.weak(text),
        Line::Error(text) => problem(ui, text),
    }
}

/// Text the user can select and copy.
fn words(ui: &mut egui::Ui, text: egui::RichText) {
    ui.add(egui::Label::new(text).selectable(true).wrap());
}

fn problem(ui: &mut egui::Ui, text: &str) {
    let color = theme::colors(ui.ctx()).danger;
    words(ui, egui::RichText::new(text).color(color));
}

fn tool_text(call: &ToolCall) -> String {
    let t = t();
    match call.tool.as_str() {
        "run_command" => {
            let id = call
                .input
                .as_ref()
                .and_then(|input| input.get("id")?.as_str());
            t.assistant_command.replace("{command}", id.unwrap_or(""))
        }
        "screenshot" => t.assistant_looked.into(),
        _ => t.assistant_read.into(),
    }
}

fn failure(why: &AgentError) -> String {
    let t = t();
    match why {
        AgentError::Version(version) => t.assistant_bad_version.replace("{version}", version),
        AgentError::Stopped => t.assistant_ended.into(),
        AgentError::ForeignTool(tool) => t.assistant_foreign_tool.replace("{tool}", tool),
        AgentError::Start(why) | AgentError::Protocol(why) => {
            t.assistant_failed.replace("{why}", why)
        }
    }
}

/// A command no undo takes back, for the user to allow.
fn ask(ui: &mut egui::Ui, what: &HeldWhat, out: &mut FrameOutput) {
    let t = t();
    let question = match what {
        HeldWhat::Export {
            photos,
            to: Some(to),
        } => (t.assistant_ask_export)(*photos, &to.display().to_string()),
        HeldWhat::Export { photos, to: None } => (t.assistant_ask_immich)(*photos),
        HeldWhat::ClearLocations => t.assistant_ask_locations.into(),
    };
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new(question).strong());
        ui.horizontal_wrapped(|ui| {
            if form::button(ui, &Button::new(t.assistant_allow, Role::Primary)).clicked() {
                push(out, AssistantAction::Answer(true));
            }
            if form::button(ui, &Button::new(t.assistant_deny, Role::Cancel)).clicked() {
                push(out, AssistantAction::Answer(false));
            }
        });
    });
}

fn message_box(ui: &mut egui::Ui, app: &App, out: &mut FrameOutput) {
    let t = t();
    let assistant = &app.assistant;
    let phase = assistant.phase();
    let ready = phase == Phase::Idle && !assistant.models().is_empty();
    ui.visuals_mut().text_cursor.blink = false;
    let mut text = assistant.draft.clone();
    // Enter sends; Shift+Enter starts a new line.
    let new_line = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
    let field = ui.add(
        egui::TextEdit::multiline(&mut text)
            .id_salt("assistant_message")
            .hint_text(t.assistant_message)
            .desired_rows(MESSAGE_ROWS)
            .desired_width(f32::INFINITY)
            .return_key(new_line),
    );
    if field.changed() {
        push(out, AssistantAction::EditDraft(text.clone()));
    }
    let focused = ui.memory(|mem| mem.has_focus(field.id));
    let enter = focused && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.any());
    let sendable = ready && !text.trim().is_empty();
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let clicked = if phase == Phase::Running {
                if form::compact_button(ui, &Button::new(t.assistant_stop, Role::Cancel)).clicked()
                {
                    push(out, AssistantAction::Stop);
                }
                false
            } else {
                let send = Button {
                    enabled: sendable,
                    ..Button::new(t.assistant_send, Role::Primary)
                };
                form::compact_button(ui, &send).clicked()
            };
            if sendable && (clicked || enter) {
                push(out, AssistantAction::Send);
            }
            model_picker(ui, app, phase == Phase::Idle, out);
        });
    });
    if let Some(model) = assistant.model() {
        form::hint(ui, &t.assistant_sends.replace("{model}", &model.name));
    }
}

fn model_picker(ui: &mut egui::Ui, app: &App, enabled: bool, out: &mut FrameOutput) {
    let current = app.assistant.model();
    let width = ui.available_width();
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_salt("assistant_model")
            .width(width)
            .truncate()
            .selected_text(current.map_or("", |m| m.name.as_str()))
            .show_ui(ui, |ui| {
                for model in app.assistant.models() {
                    let on = current == Some(model);
                    if ui.selectable_label(on, &model.name).clicked() && !on {
                        push(out, AssistantAction::SetModel(model.id.clone()));
                    }
                }
            });
    });
}
