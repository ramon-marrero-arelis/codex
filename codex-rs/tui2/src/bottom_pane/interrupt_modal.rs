use std::cell::RefCell;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Clear;
use ratatui::widgets::Paragraph;
use ratatui::widgets::StatefulWidgetRef;
use ratatui::widgets::Widget;

use crate::app_event::AppEvent;
use crate::app_event::InterruptAction;
use crate::app_event_sender::AppEventSender;
use crate::key_hint;
use crate::render::renderable::Renderable;

use super::CancellationEvent;
use super::bottom_pane_view::BottomPaneView;
use super::textarea::TextArea;
use super::textarea::TextAreaState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptFocus {
    Actions,
    Input,
}

pub(crate) struct InterruptModal {
    current_phase: String,
    app_event_tx: AppEventSender,

    textarea: TextArea,
    textarea_state: RefCell<TextAreaState>,
    focus: InterruptFocus,
    complete: bool,
}

impl InterruptModal {
    pub(crate) fn new(current_phase: Option<String>, app_event_tx: AppEventSender) -> Self {
        let phase = current_phase
            .as_ref()
            .map(|phase| phase.trim())
            .filter(|phase| !phase.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "Current task".to_string());

        Self {
            current_phase: phase,
            app_event_tx,
            textarea: TextArea::new(),
            textarea_state: RefCell::new(TextAreaState::default()),
            focus: InterruptFocus::Actions,
            complete: false,
        }
    }

    fn input_height(&self, width: u16) -> u16 {
        let inner_width = width.saturating_sub(2).max(1);
        let desired = self.textarea.desired_height(inner_width).max(1);
        desired.min(3)
    }

    fn note_text(&self) -> String {
        self.textarea.text().trim().to_string()
    }

    fn phase_line_count(&self, width: u16) -> u16 {
        if width == 0 {
            return 0;
        }
        let wrap_width = width.saturating_sub(2).max(1) as usize;
        let phase_line = format!("Currently working on: {}", self.current_phase);
        textwrap::wrap(&phase_line, wrap_width)
            .len()
            .try_into()
            .unwrap_or(u16::MAX)
    }

    fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            InterruptFocus::Actions => InterruptFocus::Input,
            InterruptFocus::Input => InterruptFocus::Actions,
        };
    }

    fn submit_message(&mut self, message: String) {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            self.complete = true;
            return;
        }
        self.app_event_tx
            .send(AppEvent::InterruptAction(InterruptAction::Message(
                trimmed.to_string(),
            )));
        self.complete = true;
    }

    fn submit_action_message(&mut self, base: &str) {
        let note = self.note_text();
        let message = if note.is_empty() {
            format!("{base}.")
        } else {
            format!("{base}: {note}")
        };
        self.submit_message(message);
    }

    fn render_line(&self, line: Line<'static>, y: u16, area: Rect, buf: &mut Buffer) -> u16 {
        if y >= area.y + area.height {
            return y;
        }
        Paragraph::new(line).render(
            Rect {
                x: area.x,
                y,
                width: area.width,
                height: 1,
            },
            buf,
        );
        y.saturating_add(1)
    }

    fn render_wrapped_line(&self, text: &str, y: u16, area: Rect, buf: &mut Buffer) -> u16 {
        let wrap_width = area.width.saturating_sub(2).max(1) as usize;
        let mut cursor = y;
        for line in textwrap::wrap(text, wrap_width) {
            let spans: Vec<Span<'static>> = vec![gutter(), Span::from(line.to_string())];
            cursor = self.render_line(Line::from(spans), cursor, area, buf);
        }
        cursor
    }

    fn render_options(&self, y: u16, area: Rect, buf: &mut Buffer) -> u16 {
        let mut cursor = y;
        cursor = self.render_line(
            Line::from(vec![gutter(), "Options:".bold()]),
            cursor,
            area,
            buf,
        );

        cursor = self.render_option_line(KeyCode::Enter, "Resume from here", cursor, area, buf);
        cursor = self.render_option_line(
            KeyCode::Char('r'),
            "Revise current approach",
            cursor,
            area,
            buf,
        );
        cursor =
            self.render_option_line(KeyCode::Char('s'), "Skip to next phase", cursor, area, buf);
        cursor = self.render_option_line(
            KeyCode::Char('b'),
            "Go back to previous phase",
            cursor,
            area,
            buf,
        );
        cursor = self.render_option_line(
            KeyCode::Char('p'),
            "Modify the overall plan",
            cursor,
            area,
            buf,
        );
        self.render_option_line(
            KeyCode::Char('q'),
            "Quit and show work so far",
            cursor,
            area,
            buf,
        )
    }

    fn render_option_line(
        &self,
        key: KeyCode,
        label: &'static str,
        y: u16,
        area: Rect,
        buf: &mut Buffer,
    ) -> u16 {
        let spans: Vec<Span<'static>> = vec![
            gutter(),
            key_hint::plain(key).into(),
            " ".into(),
            Span::from(label).dim(),
        ];
        self.render_line(Line::from(spans), y, area, buf)
    }

    fn render_hint_line(&self) -> Line<'static> {
        Line::from(vec![
            "Press ".into(),
            key_hint::plain(KeyCode::Tab).into(),
            " to switch focus, ".into(),
            key_hint::plain(KeyCode::Enter).into(),
            " to act, or ".into(),
            key_hint::plain(KeyCode::Esc).into(),
            " to resume".into(),
        ])
    }
}

impl BottomPaneView for InterruptModal {
    fn handle_key_event(&mut self, key_event: KeyEvent) {
        match key_event {
            KeyEvent {
                code: KeyCode::Esc, ..
            } => {
                self.on_ctrl_c();
            }
            KeyEvent {
                code: KeyCode::Tab, ..
            }
            | KeyEvent {
                code: KeyCode::BackTab,
                ..
            } => {
                self.toggle_focus();
            }
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::NONE,
                ..
            } => match self.focus {
                InterruptFocus::Actions => {
                    self.complete = true;
                }
                InterruptFocus::Input => {
                    let note = self.note_text();
                    if note.is_empty() {
                        self.complete = true;
                    } else {
                        self.submit_message(note);
                    }
                }
            },
            KeyEvent {
                code: KeyCode::Char('r'),
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('R'),
                ..
            } => {
                if self.focus == InterruptFocus::Actions {
                    self.submit_action_message("Revise the current approach");
                } else {
                    self.textarea.input(key_event);
                }
            }
            KeyEvent {
                code: KeyCode::Char('s'),
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('S'),
                ..
            } => {
                if self.focus == InterruptFocus::Actions {
                    self.submit_action_message("Skip to the next phase");
                } else {
                    self.textarea.input(key_event);
                }
            }
            KeyEvent {
                code: KeyCode::Char('b'),
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('B'),
                ..
            } => {
                if self.focus == InterruptFocus::Actions {
                    self.submit_action_message("Go back to the previous phase");
                } else {
                    self.textarea.input(key_event);
                }
            }
            KeyEvent {
                code: KeyCode::Char('p'),
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('P'),
                ..
            } => {
                if self.focus == InterruptFocus::Actions {
                    self.submit_action_message("Modify the overall plan");
                } else {
                    self.textarea.input(key_event);
                }
            }
            KeyEvent {
                code: KeyCode::Char('q'),
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('Q'),
                ..
            } => {
                if self.focus == InterruptFocus::Actions {
                    self.app_event_tx
                        .send(AppEvent::InterruptAction(InterruptAction::Quit));
                    self.complete = true;
                } else {
                    self.textarea.input(key_event);
                }
            }
            KeyEvent {
                code: KeyCode::Enter,
                ..
            } => {
                if self.focus == InterruptFocus::Input {
                    self.textarea.input(key_event);
                }
            }
            other => {
                if self.focus == InterruptFocus::Input {
                    self.textarea.input(other);
                }
            }
        }
    }

    fn on_ctrl_c(&mut self) -> CancellationEvent {
        self.complete = true;
        CancellationEvent::Handled
    }

    fn is_complete(&self) -> bool {
        self.complete
    }

    fn handle_paste(&mut self, pasted: String) -> bool {
        if self.focus != InterruptFocus::Input || pasted.is_empty() {
            return false;
        }
        self.textarea.insert_str(&pasted);
        true
    }
}

impl Renderable for InterruptModal {
    fn desired_height(&self, width: u16) -> u16 {
        let input_height = self.input_height(width);
        let phase_lines = self.phase_line_count(width);
        1u16 + phase_lines + 1u16 + 1u16 + 6u16 + 1u16 + 1u16 + input_height + 1u16
    }

    fn cursor_pos(&self, area: Rect) -> Option<(u16, u16)> {
        if self.focus != InterruptFocus::Input {
            return None;
        }
        if area.height < 4 || area.width <= 2 {
            return None;
        }

        let input_height = self.input_height(area.width);
        let phase_lines = self.phase_line_count(area.width);
        let input_start = area.y.saturating_add(1 + phase_lines + 1 + 1 + 6 + 1 + 1);
        let input_area = Rect {
            x: area.x.saturating_add(2),
            y: input_start,
            width: area.width.saturating_sub(2),
            height: input_height,
        };
        if input_area.height == 0 || input_area.width == 0 {
            return None;
        }
        let state = *self.textarea_state.borrow();
        self.textarea.cursor_pos_with_state(input_area, state)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }

        let mut cursor = area.y;

        cursor = self.render_line(
            Line::from(vec![gutter(), "Paused".bold()]),
            cursor,
            area,
            buf,
        );

        let phase_line = format!("Currently working on: {}", self.current_phase);
        cursor = self.render_wrapped_line(&phase_line, cursor, area, buf);

        cursor = self.render_line(Line::from(""), cursor, area, buf);
        cursor = self.render_options(cursor, area, buf);
        cursor = self.render_line(Line::from(""), cursor, area, buf);

        let input_label = if self.focus == InterruptFocus::Input {
            "Or type a new instruction:".bold()
        } else {
            "Or type a new instruction:".into()
        };
        cursor = self.render_line(Line::from(vec![gutter(), input_label]), cursor, area, buf);

        let input_height = self.input_height(area.width);
        let input_area = Rect {
            x: area.x.saturating_add(2),
            y: cursor,
            width: area.width.saturating_sub(2),
            height: input_height,
        };
        if input_area.width >= 1 && input_area.height >= 1 {
            for row in 0..input_area.height {
                Paragraph::new(Line::from(vec![gutter()])).render(
                    Rect {
                        x: area.x,
                        y: input_area.y.saturating_add(row),
                        width: 2,
                        height: 1,
                    },
                    buf,
                );
            }
            let mut state = self.textarea_state.borrow_mut();
            (&self.textarea).render_ref(input_area, buf, &mut state);
        }
        cursor = input_area.y.saturating_add(input_area.height);

        cursor = self.render_line(self.render_hint_line(), cursor, area, buf);

        if cursor < area.y + area.height {
            let blank_area = Rect {
                x: area.x,
                y: cursor,
                width: area.width,
                height: area.y + area.height - cursor,
            };
            Clear.render(blank_area, buf);
        }
    }
}

fn gutter() -> Span<'static> {
    Span::from("  ")
}
