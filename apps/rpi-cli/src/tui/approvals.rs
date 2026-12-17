//! Snapshot-driven inline approval card with risk styling, inline feedback,
//! typing-guard protection, and fullscreen review.
use super::{
    approval_fmt as approval,
    input::{Action, Editor},
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Wrap,
    },
};
use rpi_protocol::{ApprovalDecision, ApprovalId, ApprovalReply, ApprovalRequest};
use std::time::Duration;
use tokio::time::Instant;

const TYPING_ACTIVITY_WINDOW: Duration = Duration::from_millis(800);
const TYPING_GUARD_DURATION: Duration = Duration::from_millis(600);

struct Feedback {
    decision: ApprovalDecision,
    editor: Editor,
}

#[derive(Default)]
pub(super) struct Approvals {
    current: Option<ApprovalId>,
    selected: usize,
    scroll: u16,
    detailed: bool,
    fullscreen: bool,
    submitting: bool,
    error: Option<String>,
    reviewable: bool,
    armed_at: Option<Instant>,
    confirm_deny_always: bool,
    feedback: Option<Feedback>,
}

impl Approvals {
    pub fn failed(&mut self, error: String) {
        self.submitting = false;
        self.error = Some(error);
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub fn armed_at(&self, now: Instant) -> Option<Instant> {
        self.armed_at.filter(|&deadline| deadline > now)
    }

    fn is_guarded(&self, now: Instant) -> bool {
        self.armed_at.is_some_and(|deadline| now < deadline)
    }

    pub fn active_index(&self, pending: &[ApprovalRequest]) -> usize {
        if let Some(id) = &self.current
            && let Some(pos) = pending.iter().position(|req| &req.id == id)
        {
            return pos;
        }
        0
    }

    pub fn sync(
        &mut self,
        request: &ApprovalRequest,
        last_editor_activity: Option<Instant>,
        now: Instant,
    ) {
        if self.current.as_ref() != Some(&request.id) {
            let guarded = last_editor_activity
                .is_some_and(|last| now.saturating_duration_since(last) < TYPING_ACTIVITY_WINDOW);
            *self = Self {
                current: Some(request.id.clone()),
                armed_at: guarded.then_some(now + TYPING_GUARD_DURATION),
                ..Self::default()
            };
        }
    }

    pub fn event(
        &mut self,
        event: &Event,
        pending: &[ApprovalRequest],
        last_editor_activity: Option<Instant>,
        transcript_hit: bool,
        now: Instant,
    ) -> Action {
        if pending.is_empty() {
            return Action::None;
        }
        let idx = self.active_index(pending);
        let request = &pending[idx];
        self.sync(request, last_editor_activity, now);

        if let Event::Mouse(mouse) = event {
            return match mouse.kind {
                MouseEventKind::ScrollUp => {
                    if transcript_hit && !self.fullscreen {
                        Action::ScrollLines(-3)
                    } else {
                        self.scroll = self.scroll.saturating_sub(3);
                        Action::Changed
                    }
                }
                MouseEventKind::ScrollDown => {
                    if transcript_hit && !self.fullscreen {
                        Action::ScrollLines(3)
                    } else {
                        self.scroll = self.scroll.saturating_add(3);
                        Action::Changed
                    }
                }
                _ => Action::None,
            };
        }

        if self.feedback.is_some() {
            return self.feedback_event(event, request);
        }

        let Event::Key(key) = event else {
            return Action::None;
        };
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Global / navigation shortcuts available regardless of guard state.
        match key.code {
            KeyCode::Char('c') if control => {
                if self.submitting {
                    return Action::Cancel;
                }
                if request
                    .allowed_decisions
                    .contains(&ApprovalDecision::CancelRun)
                {
                    self.submitting = true;
                    self.error = None;
                    return Action::Approve(
                        request.id.clone(),
                        ApprovalReply {
                            decision: ApprovalDecision::CancelRun,
                            reason: None,
                        },
                    );
                }
                return Action::Cancel;
            }
            KeyCode::Char('n') if control => return Action::NewSession,
            KeyCode::Char('o') if control => {
                self.detailed = !self.detailed;
                self.scroll = 0;
                return Action::Changed;
            }
            KeyCode::Char('a') if control => {
                self.fullscreen = !self.fullscreen;
                self.scroll = 0;
                return Action::Changed;
            }
            KeyCode::PageUp if shift => return Action::ScrollUp,
            KeyCode::PageDown if shift => return Action::ScrollDown,
            KeyCode::Up if alt => return Action::ScrollLines(-3),
            KeyCode::Down if alt => return Action::ScrollLines(3),
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(5);
                return Action::Changed;
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(5);
                return Action::Changed;
            }
            _ => {}
        }

        if self.submitting {
            return Action::None;
        }

        // Handle Esc cleanly by layer: confirm -> fullscreen -> mild Deny.
        if key.code == KeyCode::Esc && key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
            if self.confirm_deny_always {
                self.confirm_deny_always = false;
                return Action::Changed;
            }
            if self.fullscreen {
                self.fullscreen = false;
                self.scroll = 0;
                return Action::Changed;
            }
            let decision = if request.allowed_decisions.contains(&ApprovalDecision::Deny) {
                ApprovalDecision::Deny
            } else {
                ApprovalDecision::CancelRun
            };
            self.submitting = true;
            self.error = None;
            return Action::Approve(
                request.id.clone(),
                ApprovalReply {
                    decision,
                    reason: None,
                },
            );
        }

        // Fullscreen scroll navigation.
        if self.fullscreen && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('f') if key.kind == KeyEventKind::Press => {
                    self.fullscreen = false;
                    self.scroll = 0;
                    return Action::Changed;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.scroll = self.scroll.saturating_sub(1);
                    return Action::Changed;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.scroll = self.scroll.saturating_add(1);
                    return Action::Changed;
                }
                KeyCode::Char('g') => {
                    self.scroll = 0;
                    return Action::Changed;
                }
                KeyCode::Char('G') => {
                    self.scroll = u16::MAX;
                    return Action::Changed;
                }
                _ => {}
            }
        }

        if !self.reviewable {
            return Action::None;
        }

        let choices = approval::choices(request);
        self.selected = self.selected.min(choices.len().saturating_sub(1));

        // DenyAlways confirmation sub-state.
        if self.confirm_deny_always {
            if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
                return Action::None;
            }
            return match key.code {
                KeyCode::Enter => {
                    self.confirm_deny_always = false;
                    self.submitting = true;
                    self.error = None;
                    Action::Approve(
                        request.id.clone(),
                        ApprovalReply {
                            decision: ApprovalDecision::DenyAlways,
                            reason: None,
                        },
                    )
                }
                _ => {
                    self.confirm_deny_always = false;
                    Action::Changed
                }
            };
        }

        // Queue switching when multiple approvals are pending.
        if pending.len() > 1 && key.modifiers.is_empty() && !self.fullscreen {
            match key.code {
                KeyCode::Left => {
                    let next = if idx == 0 { pending.len() - 1 } else { idx - 1 };
                    self.select_queue_item(&pending[next]);
                    return Action::Changed;
                }
                KeyCode::Right => {
                    let next = (idx + 1) % pending.len();
                    self.select_queue_item(&pending[next]);
                    return Action::Changed;
                }
                _ => {}
            }
        }

        // Arrow navigation disarms typing guard explicitly.
        if !self.fullscreen && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Up => {
                    self.armed_at = None;
                    self.selected = self.selected.saturating_sub(1);
                    return Action::Changed;
                }
                KeyCode::Down => {
                    self.armed_at = None;
                    self.selected = (self.selected + 1).min(choices.len().saturating_sub(1));
                    return Action::Changed;
                }
                _ => {}
            }
        }

        // Held keys may navigate, but must not approve the next request.
        if key.kind != KeyEventKind::Press {
            return Action::None;
        }

        // Typing guard prevents stray keystrokes right after editor activity from confirming.
        if self.is_guarded(now) {
            return Action::None;
        }

        // Quick numeric selection works in both card and fullscreen mode.
        if key.modifiers.is_empty()
            && let KeyCode::Char(number @ '1'..='4') = key.code
        {
            let index = number as usize - '1' as usize;
            let Some(choice) = choices.get(index) else {
                return Action::None;
            };
            self.submitting = true;
            self.error = None;
            return Action::Approve(
                request.id.clone(),
                ApprovalReply {
                    decision: choice.decision,
                    reason: None,
                },
            );
        }

        if self.fullscreen {
            return Action::None;
        }

        let current_choice = &choices[self.selected];

        // Tab adds an optional note to the currently selected decision (or switches session if Ctrl+Tab).
        if key.code == KeyCode::Tab && key.modifiers.is_empty() {
            self.feedback = Some(Feedback {
                decision: current_choice.decision,
                editor: Editor::default(),
            });
            return Action::Changed;
        }

        if key.code == KeyCode::Enter && key.modifiers.is_empty() {
            self.submitting = true;
            self.error = None;
            return Action::Approve(
                request.id.clone(),
                ApprovalReply {
                    decision: current_choice.decision,
                    reason: None,
                },
            );
        }

        // Inline Type-to-Steer when cursor rests on the Deny choice.
        if current_choice.inline_feedback {
            if let KeyCode::Char(c) = key.code
                && !c.is_control()
                && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            {
                let mut editor = Editor::default();
                editor.event(Event::Key(KeyEvent::new(key.code, key.modifiers)));
                self.feedback = Some(Feedback {
                    decision: ApprovalDecision::Deny,
                    editor,
                });
                return Action::Changed;
            }
            return Action::None;
        }

        // Single-key shortcuts when cursor is on Allow* choices.
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('f') => {
                    self.fullscreen = true;
                    self.scroll = 0;
                    return Action::Changed;
                }
                KeyCode::Char('e') => {
                    self.selected = choices
                        .iter()
                        .position(|c| c.decision == ApprovalDecision::Deny)
                        .unwrap_or(choices.len().saturating_sub(1));
                    self.feedback = Some(Feedback {
                        decision: ApprovalDecision::Deny,
                        editor: Editor::default(),
                    });
                    return Action::Changed;
                }
                KeyCode::Char('x') if approval::has_deny_always(request) => {
                    self.confirm_deny_always = true;
                    return Action::Changed;
                }
                _ => {}
            }
        }

        Action::None
    }

    fn select_queue_item(&mut self, request: &ApprovalRequest) {
        *self = Self {
            current: Some(request.id.clone()),
            reviewable: self.reviewable,
            ..Self::default()
        };
    }

    fn feedback_event(&mut self, event: &Event, request: &ApprovalRequest) -> Action {
        if let Event::Key(key) = event
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Esc && key.modifiers.is_empty() {
                self.feedback = None;
                return Action::Changed;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                self.feedback = None;
                if request
                    .allowed_decisions
                    .contains(&ApprovalDecision::CancelRun)
                {
                    self.submitting = true;
                    self.error = None;
                    return Action::Approve(
                        request.id.clone(),
                        ApprovalReply {
                            decision: ApprovalDecision::CancelRun,
                            reason: None,
                        },
                    );
                }
                return Action::Cancel;
            }
            if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                let fb = self.feedback.take().expect("feedback editor is active");
                let text = fb.editor.area.lines().join("\n");
                let reason = (!text.trim().is_empty()).then_some(text);
                self.submitting = true;
                self.error = None;
                return Action::Approve(
                    request.id.clone(),
                    ApprovalReply {
                        decision: fb.decision,
                        reason,
                    },
                );
            }
        }

        let Some(fb) = &mut self.feedback else {
            return Action::None;
        };
        match fb.editor.event(event.clone()) {
            Action::Submit(reason) => {
                let decision = fb.decision;
                self.feedback = None;
                self.submitting = true;
                self.error = None;
                Action::Approve(
                    request.id.clone(),
                    ApprovalReply {
                        decision,
                        reason: Some(reason),
                    },
                )
            }
            Action::ToggleDetails => {
                self.detailed = !self.detailed;
                self.scroll = 0;
                Action::Changed
            }
            Action::ScrollLines(rows) => {
                self.scroll = self.scroll.saturating_add_signed(rows);
                Action::Changed
            }
            Action::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(5);
                Action::Changed
            }
            Action::ScrollDown => {
                self.scroll = self.scroll.saturating_add(5);
                Action::Changed
            }
            Action::NextSession | Action::CyclePermissionMode => Action::None,
            action => action,
        }
    }

    fn content(&self, request: &ApprovalRequest) -> Vec<Line<'static>> {
        if self.detailed {
            return approval::details(request)
                .lines()
                .map(|line| Line::raw(line.to_owned()))
                .collect();
        }
        approval::preview_lines(request)
    }

    fn options(&self, request: &ApprovalRequest) -> Vec<Line<'static>> {
        approval::choices(request)
            .into_iter()
            .enumerate()
            .map(|(index, choice)| {
                let selected = index == self.selected;
                let prefix = if selected { "❯" } else { " " };
                let style = if selected {
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                if selected && choice.inline_feedback {
                    Line::from(vec![
                        Span::styled(format!("{prefix} {}. {} ", index + 1, choice.label), style),
                        Span::styled("(type directly or Enter)", Style::default().fg(MUTED)),
                    ])
                } else {
                    Line::styled(format!("{prefix} {}. {}", index + 1, choice.label), style)
                }
            })
            .collect()
    }

    pub fn height(
        &mut self,
        request: &ApprovalRequest,
        width: u16,
        maximum: u16,
        last_editor_activity: Option<Instant>,
        now: Instant,
    ) -> u16 {
        self.sync(request, last_editor_activity, now);
        if self.fullscreen {
            return maximum;
        }
        let inner_width = width.saturating_sub(4).max(1);
        let options = if self.feedback.is_some() {
            4
        } else if self.confirm_deny_always {
            2
        } else {
            Paragraph::new(self.options(request))
                .wrap(Wrap { trim: false })
                .line_count(inner_width)
        };
        let preview = Paragraph::new(self.content(request))
            .wrap(Wrap { trim: false })
            .line_count(inner_width);
        let preview_cap = usize::from((maximum * 2 / 5).clamp(6, 14));
        let preview = if self.detailed {
            preview.min(preview_cap.max(12))
        } else {
            preview.clamp(2, preview_cap)
        };
        (options + preview + 8 + usize::from(self.error.is_some())).min(usize::from(maximum)) as u16
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        pending: &[ApprovalRequest],
        area: Rect,
        last_editor_activity: Option<Instant>,
        now: Instant,
    ) {
        if pending.is_empty() {
            return;
        }
        let idx = self.active_index(pending);
        let request = &pending[idx];
        let total = pending.len();
        self.sync(request, last_editor_activity, now);

        let border_color = approval::risk_color(request);
        let title_left = if total > 1 {
            format!(" Permission required · {} of {total} (←/→) ", idx + 1)
        } else {
            " Permission required ".into()
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .title(title_left)
            .padding(Padding::horizontal(1));
        if self.fullscreen {
            block = block.title_top(Line::from(" Fullscreen review ").right_aligned());
        }
        let inner = block.inner(area);

        if self.fullscreen {
            self.draw_fullscreen(frame, block, inner, request, area, now);
            return;
        }

        let options = Paragraph::new(self.options(request)).wrap(Wrap { trim: false });
        let option_height = if self.feedback.is_some() {
            4
        } else if self.confirm_deny_always {
            2
        } else {
            options.line_count(inner.width.max(1)) as u16
        };
        // Reserve at least one preview row in addition to title, target, options,
        // hints and borders. Wrapped choices must never push the action away.
        self.reviewable =
            area.width >= 36 && area.height >= option_height + 8 + u16::from(self.error.is_some());
        if !self.reviewable {
            frame.render_widget(
                Paragraph::new(
                    "Permission required. Enlarge the terminal to review the action and choices. Esc denies; Ctrl+C stops the run.",
                )
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(border_color)),
                area,
            );
            return;
        }
        frame.render_widget(block, area);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(option_height),
            Constraint::Length(u16::from(self.error.is_some())),
            Constraint::Length(2),
        ])
        .split(inner);

        frame.render_widget(Paragraph::new(approval::title_line(request)), rows[0]);
        frame.render_widget(Paragraph::new(approval::subtitle_line(request)), rows[1]);

        let content = Paragraph::new(self.content(request)).wrap(Wrap { trim: false });
        let count = content.line_count(rows[2].width.max(1));
        let max_scroll = count
            .saturating_sub(usize::from(rows[2].height))
            .min(usize::from(u16::MAX)) as u16;
        self.scroll = self.scroll.min(max_scroll);
        frame.render_widget(content.scroll((self.scroll, 0)), rows[2]);

        let prompt_line = if self.submitting {
            Line::styled("Submitting decision…", Style::default().fg(MUTED))
        } else if self.is_guarded(now) {
            Line::styled(
                "Typing guard active — press ↑/↓ or wait a moment to confirm",
                Style::default().fg(Color::Yellow),
            )
        } else if self.confirm_deny_always {
            Line::styled(
                "Always deny this action? (.rpi/policy.local.toml)",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )
        } else if let Some(fb) = &self.feedback {
            if fb.decision == ApprovalDecision::Deny {
                Line::raw("What should rpi do instead?")
            } else {
                Line::raw("Attach an optional note to this decision:")
            }
        } else {
            Line::raw("Do you want to proceed?")
        };
        frame.render_widget(Paragraph::new(prompt_line), rows[3]);

        if let Some(fb) = &mut self.feedback {
            let box_title = if fb.decision == ApprovalDecision::Deny {
                " Tell rpi what to do instead "
            } else {
                " Note for this decision "
            };
            fb.editor.area.set_block(Block::bordered().title(box_title));
            frame.render_widget(&fb.editor.area, rows[4]);
        } else if self.confirm_deny_always {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled(
                        "❯ Enter  Confirm always deny (persists to .rpi/policy.local.toml)",
                        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "  Esc    Cancel and return to choices",
                        Style::default().fg(MUTED),
                    ),
                ]),
                rows[4],
            );
        } else {
            frame.render_widget(options, rows[4]);
        }

        if let Some(error) = &self.error {
            frame.render_widget(
                Paragraph::new(approval::clean(error)).style(Style::default().fg(Color::Red)),
                rows[5],
            );
        }

        let position = if max_scroll > 0 {
            format!(" · {}/{}", self.scroll + 1, max_scroll + 1)
        } else {
            String::new()
        };
        let choice_count = approval::choices(request).len();
        let deny_always_hint = if approval::has_deny_always(request) {
            " · x deny always"
        } else {
            ""
        };
        let line1 = if self.feedback.is_some() {
            "Enter submit · Esc back · Ctrl+C stop run".to_owned()
        } else if self.confirm_deny_always {
            "Enter confirm always deny · Esc back".to_owned()
        } else {
            format!(
                "↑/↓ select · Enter confirm · 1–{choice_count} quick · Tab note · Esc deny · Ctrl+C stop"
            )
        };
        let line2 = format!(
            "PgUp/PgDn scroll{position} · Shift+PgUp/Dn chat · f/Ctrl+A full · Ctrl+O {}{deny_always_hint}",
            if self.detailed { "preview" } else { "raw" }
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(line1),
                Line::styled(line2, Style::default().fg(MUTED)),
            ]),
            rows[6],
        );
    }

    fn draw_fullscreen(
        &mut self,
        frame: &mut Frame,
        block: Block<'static>,
        inner: Rect,
        request: &ApprovalRequest,
        area: Rect,
        now: Instant,
    ) {
        self.reviewable = area.width >= 36 && area.height >= 10;
        if !self.reviewable {
            frame.render_widget(
                Paragraph::new("Enlarge terminal to review fullscreen. Esc exits fullscreen."),
                area,
            );
            return;
        }
        frame.render_widget(block, area);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
        frame.render_widget(Paragraph::new(approval::title_line(request)), rows[0]);
        frame.render_widget(Paragraph::new(approval::subtitle_line(request)), rows[1]);

        let content = Paragraph::new(self.content(request)).wrap(Wrap { trim: false });
        let count = content.line_count(rows[2].width.max(1));
        let max_scroll = count
            .saturating_sub(usize::from(rows[2].height))
            .min(usize::from(u16::MAX)) as u16;
        self.scroll = self.scroll.min(max_scroll);
        frame.render_widget(content.scroll((self.scroll, 0)), rows[2]);

        if max_scroll > 0 {
            let mut sb =
                ScrollbarState::new(usize::from(max_scroll) + 1).position(usize::from(self.scroll));
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .track_symbol(None)
                    .thumb_style(Style::default().fg(MUTED)),
                rows[2],
                &mut sb,
            );
        }

        let status = if self.is_guarded(now) {
            Line::styled("Typing guard active…", Style::default().fg(Color::Yellow))
        } else {
            let choice_count = approval::choices(request).len();
            Line::from(vec![
                Span::styled(
                    format!("Quick decide: 1–{choice_count} "),
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw("· f/Esc back to card · Ctrl+C stop run"),
            ])
        };
        frame.render_widget(Paragraph::new(status), rows[3]);
        let position = if max_scroll > 0 {
            format!(" · line {}/{}", self.scroll + 1, max_scroll + 1)
        } else {
            String::new()
        };
        frame.render_widget(
            Paragraph::new(format!(
                "↑/↓ j/k PgUp/PgDn g/G scroll{position} · Ctrl+O {}",
                if self.detailed { "preview" } else { "raw" }
            ))
            .style(Style::default().fg(MUTED)),
            rows[4],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl(c: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn decision(action: Action) -> ApprovalDecision {
        let Action::Approve(_, reply) = action else {
            panic!("expected an approval response, got {action:?}");
        };
        reply.decision
    }

    fn render(panel: &mut Approvals, pending: &[ApprovalRequest], now: Instant) {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, pending, frame.area(), None, now))
            .unwrap();
    }

    #[test]
    fn selection_confirmation_and_new_requests() {
        let now = Instant::now();
        let mut request = approval::fixture();
        let mut panel = Approvals::default();
        render(&mut panel, std::slice::from_ref(&request), now);
        assert_eq!(
            panel.event(
                &Event::Paste("1\ny".into()),
                std::slice::from_ref(&request),
                None,
                false,
                now
            ),
            Action::None
        );
        panel.event(
            &key(KeyCode::Down),
            std::slice::from_ref(&request),
            None,
            false,
            now,
        );
        assert_eq!(
            decision(panel.event(
                &key(KeyCode::Enter),
                std::slice::from_ref(&request),
                None,
                false,
                now
            )),
            ApprovalDecision::AllowSession
        );
        assert_eq!(
            panel.event(
                &key(KeyCode::Enter),
                std::slice::from_ref(&request),
                None,
                false,
                now
            ),
            Action::None,
            "in-flight decisions cannot be duplicated"
        );
        request.id = ApprovalId::try_new("apr_02").unwrap();
        let mut repeat = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(
            panel.event(
                &Event::Key(repeat),
                std::slice::from_ref(&request),
                None,
                false,
                now
            ),
            Action::None
        );
        assert_eq!(
            panel.event(
                &key(KeyCode::Enter),
                std::slice::from_ref(&request),
                None,
                false,
                now
            ),
            Action::None,
            "a new request must be drawn before it can be approved"
        );
        render(&mut panel, std::slice::from_ref(&request), now);
        assert_eq!(
            decision(panel.event(
                &key(KeyCode::Enter),
                std::slice::from_ref(&request),
                None,
                false,
                now
            )),
            ApprovalDecision::AllowOnce
        );
    }

    #[test]
    fn esc_denies_gently_and_ctrl_c_cancels_run() {
        let now = Instant::now();
        let mut request = approval::fixture();
        request.session_scope = None;
        request
            .allowed_decisions
            .retain(|d| *d != ApprovalDecision::AllowSession);
        let mut panel = Approvals::default();
        render(&mut panel, std::slice::from_ref(&request), now);
        assert_eq!(
            decision(panel.event(
                &key(KeyCode::Esc),
                std::slice::from_ref(&request),
                None,
                false,
                now
            )),
            ApprovalDecision::Deny
        );
        panel.failed("try again".into());
        assert_eq!(
            decision(panel.event(&ctrl('c'), std::slice::from_ref(&request), None, false, now)),
            ApprovalDecision::CancelRun
        );
    }

    #[test]
    fn inline_type_to_steer_and_tab_note_work_without_approving_accidentally() {
        let now = Instant::now();
        let request = approval::fixture();
        let slice = std::slice::from_ref(&request);
        let mut panel = Approvals::default();
        render(&mut panel, slice, now);
        // Move to choice 3 (Deny inline feedback).
        panel.event(&key(KeyCode::Down), slice, None, false, now);
        panel.event(&key(KeyCode::Down), slice, None, false, now);
        // Typing directly on the Deny option opens inline feedback and inserts the character.
        panel.event(&key(KeyCode::Char('f')), slice, None, false, now);
        assert!(!panel.is_fullscreen());
        panel.event(&Event::Paste("ix the test".into()), slice, None, false, now);
        let Action::Approve(_, reply) = panel.event(&key(KeyCode::Enter), slice, None, false, now)
        else {
            panic!("inline feedback must submit a denial");
        };
        assert_eq!(reply.decision, ApprovalDecision::Deny);
        assert_eq!(reply.reason.as_deref(), Some("fix the test"));

        // Tab on option 1 attaches a note to AllowOnce.
        panel.failed("retry".into());
        panel.event(&key(KeyCode::Up), slice, None, false, now);
        panel.event(&key(KeyCode::Up), slice, None, false, now);
        panel.event(&key(KeyCode::Tab), slice, None, false, now);
        panel.event(
            &Event::Paste("only run unit tests".into()),
            slice,
            None,
            false,
            now,
        );
        let Action::Approve(_, reply) = panel.event(&key(KeyCode::Enter), slice, None, false, now)
        else {
            panic!("Tab note must submit selected decision with reason");
        };
        assert_eq!(reply.decision, ApprovalDecision::AllowOnce);
        assert_eq!(reply.reason.as_deref(), Some("only run unit tests"));
    }

    #[test]
    fn typing_guard_blocks_stray_keys_until_timeout_or_explicit_navigation() {
        let now = Instant::now();
        let request = approval::fixture();
        let slice = std::slice::from_ref(&request);
        let mut panel = Approvals::default();
        // Simulate editor activity 100ms ago.
        let recent_typing = Some(now - Duration::from_millis(100));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, slice, frame.area(), recent_typing, now))
            .unwrap();
        assert!(panel.armed_at(now).is_some());
        assert_eq!(
            panel.event(&key(KeyCode::Char('1')), slice, recent_typing, false, now),
            Action::None,
            "stray '1' during typing guard must not approve"
        );
        assert_eq!(
            panel.event(&key(KeyCode::Enter), slice, recent_typing, false, now),
            Action::None,
            "stray Enter during typing guard must not approve"
        );
        // After guard expires, '1' succeeds.
        let later = now + TYPING_GUARD_DURATION + Duration::from_millis(10);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Char('1')), slice, recent_typing, false, later)),
            ApprovalDecision::AllowOnce
        );
    }

    #[test]
    fn tiny_terminal_cannot_hide_action_and_still_allow_approval() {
        let now = Instant::now();
        let request = approval::fixture();
        let slice = std::slice::from_ref(&request);
        let mut panel = Approvals::default();
        let mut terminal = Terminal::new(TestBackend::new(20, 7)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, slice, frame.area(), None, now))
            .unwrap();
        assert_eq!(
            panel.event(&key(KeyCode::Enter), slice, None, false, now),
            Action::None
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('1')), slice, None, false, now),
            Action::None
        );
        assert_eq!(
            decision(panel.event(&key(KeyCode::Esc), slice, None, false, now)),
            ApprovalDecision::Deny
        );
    }

    #[test]
    fn deny_always_requires_confirmation_and_transcript_scroll_routes_cleanly() {
        let now = Instant::now();
        let mut request = approval::fixture();
        request.allowed_decisions = vec![
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowSession,
            ApprovalDecision::AllowAlways,
            ApprovalDecision::Deny,
            ApprovalDecision::DenyAlways,
            ApprovalDecision::CancelRun,
        ];
        request.risk_level = Some(rpi_protocol::RiskLevelDto::High);
        request.risk_badges = vec!["sensitive_path".into()];
        request.agent_label = Some("[Subagent: reviewer]".into());

        let slice = std::slice::from_ref(&request);
        let mut panel = Approvals::default();
        render(&mut panel, slice, now);

        // Mouse wheel hitting transcript scrolls transcript instead of approval card.
        assert_eq!(
            panel.event(
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 10,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                slice,
                None,
                true,
                now,
            ),
            Action::ScrollLines(-3)
        );

        // 'x' enters DenyAlways confirmation; Enter confirms it.
        assert_eq!(
            panel.event(&key(KeyCode::Char('x')), slice, None, false, now),
            Action::Changed
        );
        assert_eq!(
            decision(panel.event(&key(KeyCode::Enter), slice, None, false, now)),
            ApprovalDecision::DenyAlways
        );
    }

    #[test]
    fn queue_switching_and_fullscreen_review_work() {
        let now = Instant::now();
        let req1 = approval::fixture();
        let mut req2 = approval::fixture();
        req2.id = ApprovalId::try_new("apr_02").unwrap();
        req2.arguments.insert("command".into(), "git status".into());
        let pending = vec![req1, req2];

        let mut panel = Approvals::default();
        render(&mut panel, &pending, now);
        assert_eq!(panel.active_index(&pending), 0);

        // Right arrow switches to second pending approval.
        panel.event(&key(KeyCode::Right), &pending, None, false, now);
        assert_eq!(panel.active_index(&pending), 1);

        // 'f' enters fullscreen, Esc returns to card without denying.
        panel.event(&key(KeyCode::Char('f')), &pending, None, false, now);
        assert!(panel.is_fullscreen());
        assert_eq!(
            panel.event(&key(KeyCode::Esc), &pending, None, false, now),
            Action::Changed
        );
        assert!(!panel.is_fullscreen());
    }
}
