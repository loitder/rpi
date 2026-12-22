use super::{app::UiSession, transcript::sanitize};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Padding, Paragraph, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Wrap,
    },
};
use rpi_protocol::{PermissionMode, SessionId, SessionStatus};
use std::{collections::BTreeMap, path::Path};
use tokio::time::Instant;

pub(super) const ACCENT: Color = Color::Indexed(173);
pub(super) const MUTED: Color = Color::DarkGray;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DrawPhase {
    Active,
    Closing,
}

pub(super) fn draw(
    frame: &mut Frame,
    current: &SessionId,
    sessions: &mut BTreeMap<SessionId, UiSession>,
    connection_label: &str,
    phase: DrawPhase,
) {
    let closing = phase == DrawPhase::Closing;
    let area = frame.area();
    if !closing && !sessions[current].pending_approvals.is_empty() {
        let content = area.inner(Margin::new(if area.width >= 50 { 2 } else { 1 }, 0));
        draw_approval(frame, content, current, sessions);
        return;
    }
    if area.width < 20 || area.height < 7 {
        sessions
            .get_mut(current)
            .expect("current session is registered")
            .transcript
            .viewport(Rect::default());
        frame.render_widget(
            Paragraph::new(if closing {
                "Closing..."
            } else {
                "Terminal too small; resize or Ctrl+D to exit."
            }),
            area,
        );
        if !closing {
            let state = sessions
                .get_mut(current)
                .expect("current session is registered");
            state
                .skills
                .draw_panel(frame, Path::new(&state.session.cwd));
            state
                .permissions_panel
                .draw(frame, state.permissions.as_ref());
            state
                .sessions_panel
                .draw(frame, current, Path::new(&state.session.cwd));
            state.tree_panel.draw(frame);
            state.trust_prompt.draw(
                frame,
                Path::new(&state.session.cwd),
                state.permissions.as_ref(),
            );
        }
        return;
    }
    let content = area.inner(Margin::new(if area.width >= 50 { 2 } else { 1 }, 0));
    let state = &sessions[current];
    let session_height = u16::from(sessions.len() > 1 && content.height >= 12) * 2;
    let rows = Paragraph::new(state.editor.area.lines().join("\n"))
        .wrap(Wrap { trim: false })
        .line_count(content.width.saturating_sub(2));
    let input_height = (rows.clamp(1, 6) as u16 + 2).min(content.height.saturating_sub(4));
    let completion_height = if closing || state.transcript.browsing() {
        0
    } else {
        let height = state.skills.completion_height().min(
            content
                .height
                .saturating_sub(input_height + session_height + 6),
        );
        if height >= 3 { height } else { 0 }
    };
    let welcome = state.items.is_empty()
        && !state.transcript.has_temporary_content()
        && !state.skills.panel_open()
        && !state.permissions_panel.is_open()
        && !state.sessions_panel.is_open()
        && !state.tree_panel.is_open()
        && !state.trust_prompt.is_open()
        && completion_height == 0
        && content.width >= 76
        && content.height >= (input_height + session_height + 15).max(20)
        && !closing;
    let layout = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(session_height),
        Constraint::Length(if welcome { 10 } else { 0 }),
        Constraint::Min(0),
        Constraint::Length(completion_height),
        Constraint::Length(1),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .split(content);

    draw_header(frame, layout[0], state);
    if session_height > 0 {
        draw_sessions(frame, layout[1], current, sessions);
    }
    if welcome {
        draw_welcome(frame, layout[2], state);
    }

    let state = sessions
        .get_mut(current)
        .expect("current session is registered");
    let body = layout[3];
    state.transcript.viewport(body);
    state
        .transcript
        .prepare(&state.session, &state.items, body.width);
    let lines = state.transcript.window(body.height);
    frame.render_widget(Paragraph::new(lines), body);
    let (total, position) = state.transcript.position();
    if total > 0 {
        let mut scrollbar = ScrollbarState::new(total).position(position);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(None)
                .thumb_style(Style::default().fg(MUTED)),
            Rect {
                width: body.width + 1,
                ..body
            },
            &mut scrollbar,
        );
    }
    if !closing {
        state.skills.draw_completion(frame, layout[4]);
    }
    draw_status(frame, layout[5], state, connection_label, closing);
    draw_input(frame, layout[6], state, closing);
    draw_footer(frame, layout[7], state, completion_height, content.width);
    if !closing {
        state
            .skills
            .draw_panel(frame, Path::new(&state.session.cwd));
        state
            .permissions_panel
            .draw(frame, state.permissions.as_ref());
        state
            .sessions_panel
            .draw(frame, current, Path::new(&state.session.cwd));
        state.tree_panel.draw(frame);
        state.trust_prompt.draw(
            frame,
            Path::new(&state.session.cwd),
            state.permissions.as_ref(),
        );
    }
}

fn draw_approval(
    frame: &mut Frame,
    content: Rect,
    current: &SessionId,
    sessions: &mut BTreeMap<SessionId, UiSession>,
) {
    let now = Instant::now();
    let session_height = u16::from(sessions.len() > 1 && content.height >= 22) * 2;
    let state = sessions
        .get_mut(current)
        .expect("current session is registered");
    let idx = state.approvals.active_index(&state.pending_approvals);
    let fullscreen = state.approvals.is_fullscreen();
    let available = content.height.saturating_sub(2 + session_height);
    let max_card = if fullscreen {
        available
    } else {
        available.saturating_sub(4).max(available.min(12))
    };
    let request = state.pending_approvals[idx].clone();
    let height = state.approvals.height(
        &request,
        content.width,
        max_card,
        state.last_editor_activity,
        now,
    );
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(session_height),
        Constraint::Min(0),
        Constraint::Length(height),
    ])
    .split(content);
    draw_header(frame, rows[0], state);
    if session_height > 0 {
        draw_sessions(frame, rows[1], current, sessions);
    }
    let state = sessions
        .get_mut(current)
        .expect("current session is registered");
    state.transcript.viewport(rows[2]);
    if rows[2].height > 0 {
        state
            .transcript
            .prepare(&state.session, &state.items, rows[2].width);
        frame.render_widget(
            Paragraph::new(state.transcript.window(rows[2].height)),
            rows[2],
        );
    }
    state.approvals.draw(
        frame,
        &state.pending_approvals,
        rows[3],
        state.last_editor_activity,
        now,
    );
}

fn draw_header(frame: &mut Frame, area: Rect, state: &UiSession) {
    let columns = Layout::horizontal([Constraint::Length(16), Constraint::Min(0)]).split(area);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("✳ rpi ", Style::default().fg(ACCENT).bold()),
            Span::styled(
                concat!("v", env!("CARGO_PKG_VERSION")),
                Style::default().fg(MUTED),
            ),
        ])),
        columns[0],
    );
    frame.render_widget(
        Paragraph::new(sanitize(&format!(
            "{} · {}",
            state.session.model.id, state.session.cwd
        )))
        .style(Style::default().fg(MUTED))
        .right_aligned(),
        columns[1],
    );
}

fn draw_welcome(frame: &mut Frame, area: Rect, state: &UiSession) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(" Let's build something ")
        .padding(Padding::horizontal(2));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let columns =
        Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)]).split(inner);
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled("Welcome to rpi", Style::default().bold()),
            Line::default(),
            Line::styled("╭──────╮", Style::default().fg(ACCENT)),
            Line::styled("│  >_  │", Style::default().fg(ACCENT)),
            Line::styled("╰──────╯", Style::default().fg(ACCENT)),
            Line::from(sanitize(&state.session.model.id)),
            Line::styled(sanitize(&state.session.cwd), Style::default().fg(MUTED)),
        ])
        .centered(),
        columns[0],
    );
    let tips = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(MUTED))
        .padding(Padding::left(2));
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled("Start with a task", Style::default().fg(ACCENT).bold()),
            Line::from("Ask a question, fix a bug,"),
            Line::from("or describe what you want to build."),
            Line::default(),
            command_tip("/help", "Explore commands"),
            command_tip("/skills", "Discover project skills"),
            command_tip("/new", "Start a fresh session"),
        ])
        .block(tips),
        columns[1],
    );
}

fn command_tip(command: &'static str, description: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{command:<9}"), Style::default().bold()),
        Span::styled(description, Style::default().fg(MUTED)),
    ])
}

fn draw_sessions(
    frame: &mut Frame,
    area: Rect,
    current: &SessionId,
    sessions: &BTreeMap<SessionId, UiSession>,
) {
    let selected = sessions.keys().position(|id| id == current).unwrap_or(0);
    // Keep the selected session visible even when the row cannot fit every tab.
    let capacity = usize::from(area.width.saturating_sub(12) / 22).max(1);
    let start = (selected + 1).saturating_sub(capacity);
    let mut spans = vec![Span::styled("Sessions ", Style::default().fg(MUTED))];
    for (index, (id, state)) in sessions.iter().enumerate().skip(start).take(capacity) {
        let suffix: String = id
            .as_str()
            .chars()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let (status, color) = status(state.session.status);
        let pending_count = state.pending_approvals.len();
        let marker = if pending_count > 0 || state.session.status == SessionStatus::RequiresAction {
            if pending_count > 0 {
                format!("⚠{pending_count}")
            } else {
                "⚠".to_owned()
            }
        } else if state.unread {
            "●".to_owned()
        } else {
            "·".to_owned()
        };
        let style = if id == current {
            Style::default().fg(ACCENT).bold().underlined()
        } else if pending_count > 0 || state.session.status == SessionStatus::RequiresAction {
            Style::default().fg(Color::Yellow).bold()
        } else {
            Style::default().fg(color)
        };
        spans.push(Span::styled(
            format!(" {} {suffix} {marker} {status} ", index + 1),
            style,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn status(status: SessionStatus) -> (&'static str, Color) {
    match status {
        SessionStatus::Idle => ("Ready", Color::Green),
        SessionStatus::RequiresAction => ("Awaiting approval", Color::Yellow),
        SessionStatus::Busy => ("Working", ACCENT),
        SessionStatus::Cancelling => ("Cancelling", Color::Yellow),
        SessionStatus::Faulted => ("Error", Color::Red),
        SessionStatus::Closed => ("Closed", MUTED),
        _ => ("Unknown", MUTED),
    }
}

pub(super) fn permission_mode_label(
    mode: PermissionMode,
    compact: bool,
) -> (&'static str, Color, bool) {
    match mode {
        PermissionMode::ReadOnly => ("Read-only", Color::Cyan, false),
        PermissionMode::Auto => ("Auto", Color::Green, false),
        PermissionMode::FullAccess => (
            if compact { "Full" } else { "Full Access" },
            Color::Red,
            true,
        ),
    }
}

fn draw_status(
    frame: &mut Frame,
    area: Rect,
    state: &UiSession,
    connection_label: &str,
    closing: bool,
) {
    let (label, color) = if closing {
        ("Closing; waiting for tools to settle...", Color::Yellow)
    } else {
        status(state.session.status)
    };
    let mut spans = vec![Span::styled(
        format!("● {label}"),
        Style::default().fg(color),
    )];
    spans.push(Span::styled(
        format!(
            "  ·  {}  ·  {}",
            sanitize(connection_label),
            sanitize(&state.session.model.id)
        ),
        Style::default().fg(MUTED),
    ));
    let usage = &state.session.usage;
    if !usage.is_empty() {
        let total = usage
            .compute_total()
            .unwrap_or_else(|| usage.input_tokens.unwrap_or(0) + usage.output_tokens.unwrap_or(0));
        spans.push(Span::styled(
            format!("  ·  {total} tok"),
            Style::default().fg(MUTED),
        ));
    }
    if state.transcript.detailed() {
        spans.push(Span::styled(
            "  ·  Detailed transcript",
            Style::default().fg(ACCENT),
        ));
    }
    if !closing && state.session.active_run_id.is_some() {
        spans.push(Span::styled(
            "  ·  Ctrl+C cancel  ·  Send a message to steer",
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn mode_accent_color(mode: PermissionMode) -> Color {
    match mode {
        PermissionMode::ReadOnly => Color::Cyan,
        PermissionMode::Auto => ACCENT,
        PermissionMode::FullAccess => Color::Red,
    }
}

fn draw_footer(
    frame: &mut Frame,
    area: Rect,
    state: &UiSession,
    completion_height: u16,
    width: u16,
) {
    if completion_height >= 3 {
        frame.render_widget(
            Paragraph::new("↑/↓ skills · Tab/Enter complete · Esc close")
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    }
    if state.transcript.browsing() {
        let text = if width >= 76 {
            "↑/↓ tools · Enter expand/collapse · Esc input · Ctrl+O details · PgUp/PgDn scroll"
        } else {
            "↑/↓ tools · Enter toggle · Esc input"
        };
        frame.render_widget(Paragraph::new(text).style(Style::default().fg(MUTED)), area);
        return;
    }
    if let Some(toast) = state.active_toast(Instant::now()) {
        frame.render_widget(
            Paragraph::new(toast).style(Style::default().fg(ACCENT)),
            area,
        );
        return;
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let compact = width < 76;
    if let Some(perms) = &state.permissions {
        // 1. Primary mode axis: silent in default Auto; vivid human phrase in Read-only or Full Access.
        match perms.mode {
            PermissionMode::Auto => {}
            PermissionMode::ReadOnly => {
                spans.push(Span::styled(
                    "⏸ Read-only",
                    Style::default().fg(Color::Cyan).bold(),
                ));
                if !compact {
                    spans.push(Span::styled(" (Shift+Tab)", Style::default().fg(MUTED)));
                }
            }
            PermissionMode::FullAccess => {
                let text = if compact {
                    "⚠ Full Access"
                } else {
                    "⚠ Full Access · no sandbox"
                };
                spans.push(Span::styled(text, Style::default().fg(Color::Red).bold()));
            }
        }

        // 2. Active session grants (only when non-zero).
        let grants = perms.session_grants.len();
        if grants > 0 {
            if !spans.is_empty() {
                spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
            }
            let suffix = if grants == 1 { "grant" } else { "grants" };
            spans.push(Span::styled(
                format!("{grants} {suffix}"),
                Style::default().fg(ACCENT),
            ));
        }

        // 3. Exception-only safety indicators (normal enforced sandbox stays silent).
        if perms.mode != PermissionMode::FullAccess && !perms.sandbox_active {
            if !spans.is_empty() {
                spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
            }
            spans.push(Span::styled(
                "⚠ No sandbox",
                Style::default().fg(Color::Indexed(208)).bold(),
            ));
        }

        // 4. Ignored untrusted `.rpi/config.toml` entries (ordinary untrusted directories stay silent).
        if perms.ignored_untrusted_count > 0 {
            if !spans.is_empty() {
                spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
            }
            let n = perms.ignored_untrusted_count;
            let label = if width >= 96 {
                format!("Repo policy ignored ({n})")
            } else {
                "Repo policy ignored".to_owned()
            };
            spans.push(Span::styled(label, Style::default().fg(Color::Yellow)));
        }
    }

    if spans.is_empty() {
        let hints = if width >= 104 {
            "Enter send · Alt+Enter newline · Shift+Tab mode · F6 tools · Ctrl+O details · /permissions · /help"
        } else if width >= 74 {
            "Enter send · Alt+Enter newline · Shift+Tab mode · F6 tools · /help"
        } else if width >= 54 {
            "Enter send · Shift+Tab mode · /help"
        } else {
            "PgUp/PgDn scroll"
        };
        frame.render_widget(
            Paragraph::new(hints).style(Style::default().fg(MUTED)),
            area,
        );
    } else {
        if width >= 94 {
            spans.push(Span::styled(
                "  ·  /permissions · /help",
                Style::default().fg(MUTED),
            ));
        } else if width >= 68 {
            spans.push(Span::styled(
                "  ·  /permissions",
                Style::default().fg(MUTED),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}

fn draw_input(frame: &mut Frame, area: Rect, state: &mut UiSession, closing: bool) {
    let modal_open = state.skills.panel_open()
        || state.permissions_panel.is_open()
        || state.trust_prompt.is_open();
    let border = if closing || state.transcript.browsing() || modal_open {
        MUTED
    } else {
        state
            .permissions
            .as_ref()
            .map(|p| mode_accent_color(p.mode))
            .unwrap_or(ACCENT)
    };
    let block = Block::new()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(border))
        .padding(Padding::left(2));
    state.editor.area.set_block(block);
    state.editor.area.set_cursor_line_style(Style::default());
    state
        .editor
        .area
        .set_cursor_style(if state.transcript.browsing() || modal_open {
            Style::default()
        } else {
            Style::default().fg(border).add_modifier(Modifier::REVERSED)
        });
    state.editor.area.set_placeholder_text(if closing {
        "Waiting for shutdown..."
    } else if state.session.active_run_id.is_some() {
        "Add guidance while rpi is working..."
    } else {
        "Ask rpi to do something..."
    });
    state
        .editor
        .area
        .set_placeholder_style(Style::default().fg(MUTED));
    frame.render_widget(&state.editor.area, area);
    frame.render_widget(
        Paragraph::new("❯").style(Style::default().fg(border).bold()),
        Rect::new(area.x, area.y + 1, 1, 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{approval_fmt, transcript::fixture_session};
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

    fn text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn layout_fits_real_area_and_resize_preserves_each_sessions_draft() {
        let session = fixture_session();
        let id = session.id.clone();
        let mut first = UiSession::new(session.clone());
        first.editor.event(crossterm::event::Event::Paste(
            "你好 é 👨‍👩‍👧‍👦\nsecond line".into(),
        ));
        let mut other = session;
        other.id = SessionId::try_new("ses_other").unwrap();
        let other_id = other.id.clone();
        let mut sessions = BTreeMap::from([
            (id.clone(), first),
            (other_id.clone(), UiSession::new(other)),
        ]);
        for (width, height) in [(100, 24), (40, 12), (20, 7), (10, 4), (1, 1), (100, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer.area, Rect::new(0, 0, width, height));
            let symbols = text(buffer);
            if width == 100 {
                assert!(symbols.contains("Sessions"));
                assert!(symbols.contains("Welcome to rpi"));
                assert!(symbols.contains("second line"));
                assert!(symbols.contains("local"));
                assert!(symbols.contains("fixture"));
            } else if width == 40 {
                assert!(symbols.contains("Sessions"));
                assert!(!symbols.contains("Welcome to rpi"));
            }
            terminal
                .draw(|frame| draw(frame, &other_id, &mut sessions, "local", DrawPhase::Active))
                .unwrap();
            assert_eq!(sessions[&id].editor.area.lines()[1], "second line");
            assert_eq!(sessions[&other_id].editor.area.lines(), [""]);
        }
    }

    #[test]
    fn approval_keeps_conversation_header_and_draft_and_discloses_details() {
        let mut session = fixture_session();
        session.model.id = "test-model".into();
        let id = session.id.clone();
        let mut state = UiSession::new(session);
        state.pending_approvals = vec![approval_fmt::fixture()];
        state
            .transcript
            .notice("Run the tests before changing anything.");
        state.editor.replace("Keep my unsent draft");
        let mut sessions = BTreeMap::from([(id.clone(), state)]);
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        terminal
            .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        let rendered = text(terminal.backend().buffer());
        for expected in [
            "test-model",
            "Run the tests",
            "Run shell command",
            "cargo test",
            "1. Yes, allow once",
        ] {
            assert!(rendered.contains(expected), "missing {expected:?}");
        }
        assert!(!rendered.contains("apr_01"));
        let state = sessions.get_mut(&id).unwrap();
        state.approvals.event(
            &crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('o'),
                crossterm::event::KeyModifiers::CONTROL,
            )),
            &state.pending_approvals,
            None,
            false,
            Instant::now(),
        );
        terminal
            .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        assert!(text(terminal.backend().buffer()).contains("apr_01"));
        sessions.get_mut(&id).unwrap().pending_approvals.clear();
        terminal
            .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        assert!(text(terminal.backend().buffer()).contains("Keep my unsent draft"));
    }

    #[test]
    fn conversation_uses_full_width_and_closing_remains_visible() {
        let mut session = fixture_session();
        session.status = SessionStatus::Idle;
        session.active_run_id = None;
        session.model.id = "test-model".into();
        let id = session.id.clone();
        let mut state = UiSession::new(session);
        state.transcript.notice("A conversation message");
        let mut sessions = BTreeMap::from([(id.clone(), state)]);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &id,
                    &mut sessions,
                    "http://127.0.0.1:4096",
                    DrawPhase::Active,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let symbols = text(buffer);
        assert!(!symbols.contains("Welcome to rpi"));
        assert!(!symbols.contains("Sessions"));
        assert!(symbols.contains("Ready"));
        assert!(symbols.contains("http://127.0.0.1:4096"));
        assert!(symbols.contains("test-model"));
        assert!(symbols.contains("Ask rpi to do something..."));
        assert_eq!(
            buffer[(2, 2)].symbol(),
            "A",
            "conversation starts at the content margin"
        );
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &id,
                    &mut sessions,
                    "http://127.0.0.1:4096",
                    DrawPhase::Closing,
                )
            })
            .unwrap();
        assert!(
            text(terminal.backend().buffer()).contains("Closing; waiting for tools to settle...")
        );
    }

    #[test]
    fn multiline_input_keeps_status_and_hints_when_welcome_no_longer_fits() {
        let session = fixture_session();
        let id = session.id.clone();
        let mut state = UiSession::new(session);
        state.editor.event(crossterm::event::Event::Paste(
            "first\nsecond\nthird\nfourth\nfifth\nsixth".into(),
        ));
        let mut sessions = BTreeMap::from([(id.clone(), state)]);
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        let symbols = text(terminal.backend().buffer());
        assert!(!symbols.contains("Welcome to rpi"));
        for expected in ["first", "sixth", "Working", "Alt+Enter newline"] {
            assert!(symbols.contains(expected), "missing {expected:?}");
        }
    }

    #[test]
    fn session_overflow_keeps_current_and_unread_session_visible() {
        let mut sessions = BTreeMap::new();
        for index in 0..12 {
            let mut session = fixture_session();
            session.id = SessionId::try_new(format!("ses_s{index:02}")).unwrap();
            let mut state = UiSession::new(session.clone());
            state.unread = index == 10;
            sessions.insert(session.id, state);
        }
        let current = SessionId::try_new("ses_s11").unwrap();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| draw(frame, &current, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        let symbols = text(terminal.backend().buffer());
        assert!(symbols.contains("12 es_s11"));
        assert!(symbols.contains("11 es_s10 ●"));
    }

    #[test]
    fn footer_is_quiet_in_sandboxed_auto_and_surfaces_exceptions() {
        let session = fixture_session();
        let id = session.id.clone();

        // 1. Default Auto + enforced workspace-write + no ignored repo rules => completely quiet.
        let mut quiet = UiSession::new(session.clone());
        quiet.permissions = Some(rpi_protocol::SessionPermissionsView {
            session_id: id.clone(),
            live: true,
            mode: PermissionMode::Auto,
            sandbox_mode: rpi_protocol::SandboxMode::WorkspaceWrite,
            sandbox_active: true,
            sandbox_unavailable_reason: None,
            workspace_trust: rpi_protocol::WorkspaceTrust::Untrusted,
            workspace_trust_known: false,
            ignored_untrusted_count: 0,
            repo_policy_summary: None,
            allow_full_access: true,
            effective_rules: Vec::new(),
            shadowed_warnings: Vec::new(),
            session_grants: Vec::new(),
        });
        let mut quiet_sessions = BTreeMap::from([(id.clone(), quiet)]);
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal
            .draw(|frame| draw(frame, &id, &mut quiet_sessions, "local", DrawPhase::Active))
            .unwrap();
        let quiet_text = text(terminal.backend().buffer());
        assert!(!quiet_text.contains("[Auto]"));
        assert!(!quiet_text.contains("[untrusted]"));
        assert!(!quiet_text.contains("[workspace-write]"));
        assert!(!quiet_text.contains("No sandbox"));
        assert!(!quiet_text.contains("Repo policy ignored"));
        assert!(quiet_text.contains("Shift+Tab mode"));

        // 2. Read-only mode + grants + inactive sandbox + ignored repo rules => clear indicators.
        let mut first = UiSession::new(session.clone());
        first.permissions = Some(rpi_protocol::SessionPermissionsView {
            session_id: id.clone(),
            live: true,
            mode: PermissionMode::ReadOnly,
            sandbox_mode: rpi_protocol::SandboxMode::ReadOnly,
            sandbox_active: false,
            sandbox_unavailable_reason: Some("seatbelt disabled".into()),
            workspace_trust: rpi_protocol::WorkspaceTrust::Untrusted,
            workspace_trust_known: true,
            ignored_untrusted_count: 2,
            repo_policy_summary: None,
            allow_full_access: true,
            effective_rules: Vec::new(),
            shadowed_warnings: Vec::new(),
            session_grants: vec![rpi_protocol::SessionGrant {
                id: "grt_1".into(),
                summary: "tool=bash".into(),
                scope: rpi_protocol::ApprovalScope::Command {
                    command: "cargo test".into(),
                },
                created_at: None,
            }],
        });

        let mut other = session;
        other.id = SessionId::try_new("ses_other").unwrap();
        other.status = SessionStatus::RequiresAction;
        let other_id = other.id.clone();
        let mut second = UiSession::new(other);
        second.pending_approvals = vec![approval_fmt::fixture()];

        let mut sessions = BTreeMap::from([(id.clone(), first), (other_id, second)]);
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
            .unwrap();
        let symbols = text(terminal.backend().buffer());
        assert!(symbols.contains("Read-only"));
        assert!(symbols.contains("1 grant"));
        assert!(symbols.contains("No sandbox"));
        assert!(symbols.contains("Repo policy ignored (2)"));
        assert!(symbols.contains("⚠1"));
        assert!(!symbols.contains("[workspace-write]"));
    }

    #[test]
    fn skill_panel_and_completion_fit_the_conversation_layout_and_hide_on_shutdown() {
        let session = fixture_session();
        let id = session.id.clone();
        let mut state = UiSession::new(session);
        state.skills = crate::tui::skills::Skills::new(crate::tui::skills::fixture());
        state.editor.replace("/skill rust");
        state.skills.sync(&state.editor);
        let mut sessions = BTreeMap::from([(id.clone(), state)]);
        for (width, height) in [(120, 32), (80, 24), (45, 18), (20, 7), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
                .unwrap();
            if width >= 80 {
                let symbols = text(terminal.backend().buffer());
                assert!(symbols.contains("rust-port"));
                assert!(symbols.contains("Tab/Enter complete"));
                assert!(!symbols.contains("Welcome to rpi"));
                assert!(symbols.contains("Working"));
            }
            assert_eq!(sessions[&id].editor.area.lines(), ["/skill rust"]);
        }
        sessions
            .get_mut(&id)
            .unwrap()
            .skills
            .open(crate::tui::skills::fixture());
        for (width, height) in [(100, 24), (80, 24), (45, 18), (20, 7), (1, 1), (100, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Active))
                .unwrap();
            if width >= 80 {
                let symbols = text(terminal.backend().buffer());
                assert!(symbols.contains("Skills · 4 / 4"));
                assert!(symbols.contains("Search skills…"));
                assert!(symbols.contains("rust-review"));
                assert!(symbols.contains("Enter use"));
            }
            terminal
                .draw(|frame| draw(frame, &id, &mut sessions, "local", DrawPhase::Closing))
                .unwrap();
            if width >= 80 {
                let symbols = text(terminal.backend().buffer());
                assert!(symbols.contains("Closing; waiting for tools to settle..."));
                assert!(!symbols.contains("Skills · 4 / 4"));
            }
        }
    }
}
