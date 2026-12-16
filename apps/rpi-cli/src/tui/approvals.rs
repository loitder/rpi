//! Snapshot-driven inline approval card, with explicit selection and confirmation.
use super::{
    approval_fmt as approval,
    input::{Action, Editor},
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Padding, Paragraph, Wrap},
};
use rpi_protocol::{ApprovalDecision, ApprovalId, ApprovalReply, ApprovalRequest};

#[derive(Default)]
pub(super) struct Approvals {
    current: Option<ApprovalId>,
    selected: usize,
    scroll: u16,
    detailed: bool,
    submitting: bool,
    error: Option<String>,
    reviewable: bool,
    feedback: Option<Editor>,
}

impl Approvals {
    pub fn failed(&mut self, error: String) {
        self.submitting = false;
        self.error = Some(error);
    }

    pub fn event(&mut self, event: &Event, request: &ApprovalRequest) -> Action {
        self.sync(request);
        if let Some(editor) = &mut self.feedback {
            if matches!(event, Event::Key(key) if key.code == KeyCode::Esc && key.kind == KeyEventKind::Press)
            {
                self.feedback = None;
                return Action::Changed;
            }
            return match editor.event(event.clone()) {
                Action::Submit(reason) => {
                    self.feedback = None;
                    self.submitting = true;
                    Action::Approve(
                        request.id.clone(),
                        ApprovalReply {
                            decision: ApprovalDecision::Deny,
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
                action => action,
            };
        }
        if let Event::Mouse(mouse) = event {
            match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(3),
                MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(3),
                _ => return Action::None,
            }
            return Action::Changed;
        }
        let Event::Key(key) = event else {
            return Action::None;
        };
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if control => return Action::Cancel,
            KeyCode::Tab => return Action::NextSession,
            KeyCode::Char('n') if control => return Action::NewSession,
            KeyCode::Char('o') if control => {
                self.detailed = !self.detailed;
                self.scroll = 0;
                return Action::Changed;
            }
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
        if key.code == KeyCode::Esc && key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
            self.submitting = true;
            return Action::Approve(
                request.id.clone(),
                ApprovalReply {
                    decision: ApprovalDecision::CancelRun,
                    reason: None,
                },
            );
        }
        if !self.reviewable {
            return Action::None;
        }
        let choices = approval::choices(request);
        match key.code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                return Action::Changed;
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(choices.len() - 1);
                return Action::Changed;
            }
            _ => {}
        }
        // Held keys may navigate, but must not approve the next request.
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return Action::None;
        }
        let decision = match key.code {
            KeyCode::Enter => choices[self.selected].0,
            KeyCode::Char(number @ '1'..='5') => {
                let index = number as usize - '1' as usize;
                let Some((decision, _)) = choices.get(index) else {
                    return Action::None;
                };
                *decision
            }
            KeyCode::Esc => ApprovalDecision::CancelRun,
            KeyCode::Char('e') => {
                self.feedback = Some(Editor::default());
                self.selected = choices
                    .iter()
                    .position(|(d, _)| *d == ApprovalDecision::Deny)
                    .unwrap_or(choices.len() - 1);
                return Action::Changed;
            }
            _ => return Action::None,
        };
        self.submitting = true;
        self.error = None;
        Action::Approve(
            request.id.clone(),
            ApprovalReply {
                decision,
                reason: None,
            },
        )
    }

    fn sync(&mut self, request: &ApprovalRequest) {
        if self.current.as_ref() != Some(&request.id) {
            *self = Self {
                current: Some(request.id.clone()),
                ..Self::default()
            };
        }
    }

    fn content(&self, request: &ApprovalRequest) -> Vec<Line<'static>> {
        if self.detailed {
            return approval::details(request)
                .lines()
                .map(|line| Line::raw(line.to_owned()))
                .collect();
        }
        approval::preview(request)
            .into_iter()
            .map(|(marker, text)| {
                let color = match marker {
                    '-' => Color::Red,
                    '+' => Color::Green,
                    _ => Color::Reset,
                };
                Line::styled(format!("{marker} {text}"), Style::default().fg(color))
            })
            .collect()
    }

    fn options(&self, request: &ApprovalRequest) -> Vec<Line<'static>> {
        approval::choices(request)
            .into_iter()
            .enumerate()
            .map(|(index, (_, label))| {
                let selected = index == self.selected;
                Line::styled(
                    format!(
                        "{} {}. {label}",
                        if selected { "❯" } else { " " },
                        index + 1
                    ),
                    if selected {
                        Style::default().fg(ACCENT).bold()
                    } else {
                        Style::default()
                    },
                )
            })
            .collect()
    }

    pub fn height(&mut self, request: &ApprovalRequest, width: u16, maximum: u16) -> u16 {
        self.sync(request);
        let width = width.saturating_sub(4).max(1);
        let options = if self.feedback.is_some() {
            4
        } else {
            Paragraph::new(self.options(request))
                .wrap(Wrap { trim: false })
                .line_count(width)
        };
        let preview = Paragraph::new(self.content(request))
            .wrap(Wrap { trim: false })
            .line_count(width);
        let preview = if self.detailed {
            preview.min(12)
        } else {
            preview.clamp(2, 6)
        };
        (options + preview + 8 + usize::from(self.error.is_some())).min(usize::from(maximum)) as u16
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        request: &ApprovalRequest,
        area: Rect,
        pending: usize,
    ) {
        self.sync(request);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(if pending > 1 {
                format!(" Permission required · 1 of {pending} ")
            } else {
                " Permission required ".into()
            })
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        let options = Paragraph::new(self.options(request)).wrap(Wrap { trim: false });
        let option_height = if self.feedback.is_some() {
            4
        } else {
            options.line_count(inner.width.max(1)) as u16
        };
        // Reserve at least one preview row in addition to title, target, options,
        // hints and borders. Wrapped choices must never push the action away.
        self.reviewable =
            area.width >= 36 && area.height >= option_height + 8 + u16::from(self.error.is_some());
        if !self.reviewable {
            frame.render_widget(
                Paragraph::new("Permission required. Enlarge the terminal to review the action and choices. Esc stops the run.")
                    .wrap(Wrap { trim: false }).style(Style::default().fg(ACCENT)),
                area,
            );
            return;
        }
        frame.render_widget(block, area);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(option_height),
            Constraint::Length(u16::from(self.error.is_some())),
            Constraint::Length(2),
        ])
        .split(inner);
        frame.render_widget(
            Paragraph::new(approval::title(request)).style(Style::default().bold()),
            rows[0],
        );
        frame.render_widget(
            Paragraph::new(approval::location(request)).style(Style::default().fg(MUTED)),
            rows[1],
        );
        let content = Paragraph::new(self.content(request)).wrap(Wrap { trim: false });
        let count = content.line_count(rows[2].width.max(1));
        let max_scroll = count
            .saturating_sub(usize::from(rows[2].height))
            .min(usize::from(u16::MAX)) as u16;
        self.scroll = self.scroll.min(max_scroll);
        frame.render_widget(content.scroll((self.scroll, 0)), rows[2]);
        frame.render_widget(
            Paragraph::new(if self.submitting {
                "Submitting decision…"
            } else if self.feedback.is_some() {
                "What should the agent do instead?"
            } else {
                "Do you want to proceed?"
            }),
            rows[3],
        );
        if let Some(editor) = &mut self.feedback {
            editor
                .area
                .set_block(Block::bordered().title(" Tell the agent what to do instead "));
            frame.render_widget(&editor.area, rows[4]);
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
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![Span::raw(if self.feedback.is_some() {
                    "Enter send feedback & deny · Esc back · Ctrl+C stop".into()
                } else {
                    format!("↑/↓ select · Enter confirm · 1–{choice_count} choose · Esc stop")
                })]),
                Line::styled(
                    format!(
                        "PgUp/PgDn scroll{position} · Ctrl+O {} · e feedback · Tab sessions",
                        if self.detailed { "preview" } else { "details" }
                    ),
                    Style::default().fg(MUTED),
                ),
            ]),
            rows[6],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn decision(action: Action) -> ApprovalDecision {
        let Action::Approve(_, reply) = action else {
            panic!("expected an approval response");
        };
        reply.decision
    }

    fn render(panel: &mut Approvals, request: &ApprovalRequest) {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, request, frame.area(), 1))
            .unwrap();
    }

    #[test]
    fn selection_confirmation_and_new_requests() {
        let mut request = approval::fixture();
        let mut panel = Approvals::default();
        render(&mut panel, &request);
        assert_eq!(
            panel.event(&Event::Paste("1\ny".into()), &request),
            Action::None
        );
        panel.event(&key(KeyCode::Down), &request);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Enter), &request)),
            ApprovalDecision::AllowSession
        );
        assert_eq!(
            panel.event(&key(KeyCode::Enter), &request),
            Action::None,
            "in-flight decisions cannot be duplicated"
        );
        request.id = ApprovalId::try_new("apr_02").unwrap();
        let mut repeat = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(panel.event(&Event::Key(repeat), &request), Action::None);
        assert_eq!(
            panel.event(&key(KeyCode::Enter), &request),
            Action::None,
            "a new request must be drawn before it can be approved"
        );
        render(&mut panel, &request);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Enter), &request)),
            ApprovalDecision::AllowOnce
        );
    }

    #[test]
    fn forced_confirmation_has_no_session_choice_and_escape_stops_run() {
        let mut request = approval::fixture();
        request.session_scope = None;
        request
            .allowed_decisions
            .retain(|d| *d != ApprovalDecision::AllowSession);
        let mut panel = Approvals::default();
        render(&mut panel, &request);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Char('2')), &request)),
            ApprovalDecision::Deny
        );
        panel.failed("try again".into());
        assert_eq!(
            decision(panel.event(&key(KeyCode::Esc), &request)),
            ApprovalDecision::CancelRun
        );
    }

    #[test]
    fn denial_feedback_is_edited_without_approving_and_can_be_abandoned() {
        let request = approval::fixture();
        let mut panel = Approvals::default();
        render(&mut panel, &request);
        panel.event(&key(KeyCode::Char('e')), &request);
        panel.event(&Event::Paste("Use cargo check instead".into()), &request);
        let Action::Approve(_, reply) = panel.event(&key(KeyCode::Enter), &request) else {
            panic!("feedback must submit a denial");
        };
        assert_eq!(reply.decision, ApprovalDecision::Deny);
        assert_eq!(reply.reason.as_deref(), Some("Use cargo check instead"));
        panel.failed("retry".into());
        panel.event(&key(KeyCode::Char('e')), &request);
        assert_eq!(panel.event(&key(KeyCode::Esc), &request), Action::Changed);
        assert!(panel.feedback.is_none());
    }

    #[test]
    fn tiny_terminal_cannot_hide_the_action_and_still_allow_approval() {
        let request = approval::fixture();
        let mut panel = Approvals::default();
        let mut terminal = Terminal::new(TestBackend::new(20, 7)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, &request, frame.area(), 1))
            .unwrap();
        assert_eq!(panel.event(&key(KeyCode::Enter), &request), Action::None);
        assert_eq!(
            panel.event(&key(KeyCode::Char('1')), &request),
            Action::None
        );
        assert_eq!(
            decision(panel.event(&key(KeyCode::Esc), &request)),
            ApprovalDecision::CancelRun
        );
    }

    #[test]
    fn long_preview_keeps_choices_visible_and_can_be_scrolled() {
        let mut request = approval::fixture();
        request.arguments.insert(
            "command".into(),
            ("echo 你好\n".repeat(100) + "LAST LINE").into(),
        );
        let mut panel = Approvals::default();
        for (width, height) in [(100, 22), (60, 20), (40, 20)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| panel.draw(frame, &request, frame.area(), 1))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("1. Yes, allow once"));
            assert!(text.contains("3. No, let the agent"));
            assert!(!text.contains("apr_01"), "internal ids belong in details");
        }
        for _ in 0..30 {
            panel.event(&key(KeyCode::PageDown), &request);
        }
        let mut terminal = Terminal::new(TestBackend::new(100, 22)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, &request, frame.area(), 1))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("LAST LINE"));
    }

    #[test]
    fn allow_always_deny_always_and_risk_badges_render_and_select_with_keys_1_to_5() {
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

        let title = approval::title(&request);
        assert!(title.contains("[Subagent: reviewer]"));
        assert!(title.contains("[HIGH · sensitive_path]"));

        let mut panel = Approvals::default();
        render(&mut panel, &request);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Char('3')), &request)),
            ApprovalDecision::AllowAlways
        );

        request.id = ApprovalId::try_new("apr_05").unwrap();
        render(&mut panel, &request);
        assert_eq!(
            decision(panel.event(&key(KeyCode::Char('5')), &request)),
            ApprovalDecision::DenyAlways
        );
    }
}
