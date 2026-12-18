//! Interactive `/sessions` modal picker for switching, creating, renaming, archiving, and deleting sessions.

use super::{
    input::Action,
    transcript::sanitize,
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
};
use ratatui_textarea::{CursorMove, TextArea};
use rpi_protocol::{Session, SessionId, SessionStatus};
use std::path::Path;

const PANEL_WIDTH: u16 = 104;

#[derive(Default)]
enum PanelMode {
    #[default]
    Browse,
    Rename {
        session_id: SessionId,
        input: Box<TextArea<'static>>,
    },
    ConfirmDelete {
        session_id: SessionId,
        label: String,
    },
}

#[derive(Default)]
pub(super) struct SessionsPanel {
    open: bool,
    sessions: Vec<Session>,
    selected: usize,
    scroll: usize,
    global: bool,
    include_archived: bool,
    mode: PanelMode,
    notice: Option<String>,
}

impl SessionsPanel {
    pub fn open(&mut self, sessions: Vec<Session>, global: bool, include_archived: bool) {
        self.open = true;
        self.global = global;
        self.include_archived = include_archived;
        self.mode = PanelMode::Browse;
        self.notice = None;
        self.sync(sessions);
    }

    pub fn sync(&mut self, sessions: Vec<Session>) {
        let prev_id = self
            .sessions
            .get(self.selected)
            .map(|session| session.id.clone());
        self.sessions = sessions;
        if let Some(prev_id) = prev_id
            && let Some(pos) = self.sessions.iter().position(|s| s.id == prev_id)
        {
            self.selected = pos;
        } else if self.sessions.is_empty() {
            self.selected = 0;
            self.scroll = 0;
        } else {
            self.selected = self.selected.min(self.sessions.len() - 1);
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn global(&self) -> bool {
        self.global
    }

    pub fn include_archived(&self) -> bool {
        self.include_archived
    }

    pub fn set_notice(&mut self, message: impl Into<String>) {
        self.notice = Some(message.into());
    }

    pub fn close(&mut self) -> bool {
        if self.open {
            self.open = false;
            self.mode = PanelMode::Browse;
            self.notice = None;
            true
        } else {
            false
        }
    }

    pub fn event(&mut self, event: &Event, current_id: &SessionId) -> Action {
        if !self.open {
            return Action::None;
        }
        if let Event::Mouse(mouse) = event {
            if !matches!(self.mode, PanelMode::Browse) {
                return Action::None;
            }
            return match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.move_selection(-1);
                    Action::Changed
                }
                MouseEventKind::ScrollDown => {
                    self.move_selection(1);
                    Action::Changed
                }
                _ => Action::None,
            };
        }
        if let Event::Paste(text) = event {
            if let PanelMode::Rename { input, .. } = &mut self.mode {
                let single_line = text.split(['\r', '\n']).next().unwrap_or_default();
                input.insert_str(sanitize(single_line));
                return Action::Changed;
            }
            return Action::None;
        }
        if matches!(event, Event::Resize(_, _)) {
            return Action::Changed;
        }
        let Event::Key(key) = event else {
            return Action::None;
        };
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);

        match &mut self.mode {
            PanelMode::Rename { session_id, input } => match key.code {
                KeyCode::Esc => {
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Char('c') if control => {
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Enter => {
                    let title = input.lines().join(" ").trim().to_owned();
                    if title.is_empty() {
                        self.notice = Some("Title cannot be blank.".into());
                        return Action::Changed;
                    }
                    let id = session_id.clone();
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::RenameSession {
                        session_id: id,
                        title,
                    }
                }
                _ => {
                    input.input(*key);
                    Action::Changed
                }
            },
            PanelMode::ConfirmDelete { session_id, .. } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    let id = session_id.clone();
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::DeleteSession(id)
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Char('c') if control => {
                    self.mode = PanelMode::Browse;
                    self.notice = None;
                    Action::Changed
                }
                _ => Action::None,
            },
            PanelMode::Browse => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.close();
                    Action::Changed
                }
                KeyCode::Char('c') if control => {
                    self.close();
                    Action::Changed
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_selection(-1);
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_selection(1);
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Enter => {
                    let Some(target) = self.sessions.get(self.selected) else {
                        return Action::None;
                    };
                    let id = target.id.clone();
                    self.close();
                    Action::ResumeSession(id)
                }
                KeyCode::Char('n') => {
                    self.close();
                    Action::NewSession
                }
                KeyCode::Char('g') => {
                    self.global = !self.global;
                    self.notice = None;
                    Action::RefreshSessions {
                        global: self.global,
                        include_archived: self.include_archived,
                    }
                }
                KeyCode::Char('a') => {
                    self.include_archived = !self.include_archived;
                    self.notice = None;
                    Action::RefreshSessions {
                        global: self.global,
                        include_archived: self.include_archived,
                    }
                }
                KeyCode::Char('r') => {
                    let Some(target) = self.sessions.get(self.selected) else {
                        return Action::None;
                    };
                    let mut input =
                        TextArea::from([target.title.as_deref().unwrap_or_default().to_owned()]);
                    input.move_cursor(CursorMove::End);
                    self.mode = PanelMode::Rename {
                        session_id: target.id.clone(),
                        input: Box::new(input),
                    };
                    self.notice = None;
                    Action::Changed
                }
                KeyCode::Char('x') => {
                    let Some(target) = self.sessions.get(self.selected) else {
                        return Action::None;
                    };
                    let id = target.id.clone();
                    let archived = target.archived_at.is_none();
                    self.notice = None;
                    Action::ArchiveSession {
                        session_id: id,
                        archived,
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    let Some(target) = self.sessions.get(self.selected) else {
                        return Action::None;
                    };
                    if &target.id == current_id {
                        self.notice = Some(
                            "Cannot delete the active session; switch or press n first.".into(),
                        );
                        return Action::Changed;
                    }
                    let label = target
                        .title
                        .as_deref()
                        .map(sanitize)
                        .unwrap_or_else(|| target.id.to_string());
                    self.mode = PanelMode::ConfirmDelete {
                        session_id: target.id.clone(),
                        label,
                    };
                    self.notice = None;
                    Action::Changed
                }
                _ => Action::None,
            },
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, current_id: &SessionId, cwd: &Path) {
        if !self.open {
            return;
        }
        let area = modal_area(frame.area());
        if area.width < 24 || area.height < 8 {
            return;
        }
        frame.render_widget(Clear, area);

        let scope_label = if self.global {
            "All workspaces".to_owned()
        } else {
            cwd.file_name()
                .and_then(|n| n.to_str())
                .map(sanitize)
                .unwrap_or_else(|| sanitize(&cwd.display().to_string()))
        };
        let archived_tag = if self.include_archived {
            " · +archived"
        } else {
            ""
        };
        let title = format!(
            " Sessions · {scope_label}{archived_tag} ({}) ",
            self.sessions.len()
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(Line::from(Span::styled(
                title,
                Style::default().fg(ACCENT).bold(),
            )))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let notice_height = u16::from(self.notice.is_some());
        let footer_height = match self.mode {
            PanelMode::Browse => 1,
            PanelMode::Rename { .. } | PanelMode::ConfirmDelete { .. } => 2,
        };
        let rows = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(notice_height),
            Constraint::Length(footer_height),
        ])
        .split(inner);

        let visible_rows = rows[0].height as usize;
        self.ensure_scroll(visible_rows);

        if self.sessions.is_empty() {
            let empty_msg = if self.global {
                "No sessions found. Press n to create a new session."
            } else {
                "No sessions in this workspace. Press g for all workspaces or n for a new session."
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    empty_msg,
                    Style::default().fg(MUTED),
                ))),
                rows[0],
            );
        } else {
            let list_width = rows[0].width as usize;
            let lines: Vec<Line<'static>> = self
                .sessions
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(visible_rows)
                .map(|(index, session)| {
                    format_session_row(
                        session,
                        index == self.selected,
                        &session.id == current_id,
                        self.global,
                        list_width,
                    )
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), rows[0]);
        }

        if let Some(notice) = &self.notice {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    sanitize(notice),
                    Style::default().fg(Color::Yellow),
                ))),
                rows[1],
            );
        }

        match &mut self.mode {
            PanelMode::Browse => {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        "↑↓ move · Enter switch · n new · r rename · x archive · d delete · g scope · a archived · Esc close",
                        Style::default().fg(MUTED),
                    ))),
                    rows[2],
                );
            }
            PanelMode::Rename { input, .. } => {
                let rename_rows =
                    Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(rows[2]);
                let prompt_cols = Layout::horizontal([Constraint::Length(8), Constraint::Min(1)])
                    .split(rename_rows[0]);
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        "Rename: ",
                        Style::default().fg(ACCENT).bold(),
                    ))),
                    prompt_cols[0],
                );
                frame.render_widget(input.as_ref(), prompt_cols[1]);
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        "Enter save · Esc cancel",
                        Style::default().fg(MUTED),
                    ))),
                    rename_rows[1],
                );
            }
            PanelMode::ConfirmDelete { label, .. } => {
                let confirm_rows =
                    Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(rows[2]);
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            "Delete permanently: ",
                            Style::default().fg(Color::Red).bold(),
                        ),
                        Span::raw(truncate_chars(label, 52)),
                        Span::styled(" ? [y/N]", Style::default().fg(Color::Yellow).bold()),
                    ])),
                    confirm_rows[0],
                );
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        "y/Enter confirm delete · n/Esc cancel",
                        Style::default().fg(MUTED),
                    ))),
                    confirm_rows[1],
                );
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.sessions.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.sessions.len() - 1;
        self.selected = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            (self.selected + delta as usize).min(last)
        };
    }

    fn ensure_scroll(&mut self, visible_rows: usize) {
        if visible_rows == 0 || self.sessions.is_empty() {
            self.scroll = 0;
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible_rows {
            self.scroll = self.selected + 1 - visible_rows;
        }
    }
}

fn format_session_row(
    session: &Session,
    selected: bool,
    is_current: bool,
    show_cwd: bool,
    width: usize,
) -> Line<'static> {
    let pointer = if selected { "› " } else { "  " };
    let (dot, dot_color) = if session.archived_at.is_some() {
        ("◌", MUTED)
    } else if session.loaded {
        match session.status {
            SessionStatus::RequiresAction => ("●", Color::Yellow),
            SessionStatus::Busy => ("●", Color::Cyan),
            _ => ("●", Color::Green),
        }
    } else {
        ("○", MUTED)
    };

    let raw_title = session
        .title
        .as_deref()
        .map(sanitize)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| session.id.to_string());
    let short_model = session
        .model
        .id
        .split_once('/')
        .map_or(session.model.id.as_str(), |(_, m)| m);
    let updated = compact_timestamp(session.updated_at.as_str());

    let mut meta_parts = Vec::new();
    if is_current {
        meta_parts.push("current".to_owned());
    }
    if session.archived_at.is_some() {
        meta_parts.push("archived".to_owned());
    }
    if show_cwd {
        meta_parts.push(compact_cwd(&session.cwd));
    }
    meta_parts.push(sanitize(short_model));
    meta_parts.push(updated);
    let meta = format!("  {}", meta_parts.join(" · "));

    // Reserve space for pointer + dot + spacing + meta, keeping the title readable.
    let prefix_len = 4; // "› ● "
    let meta_len = meta.chars().count();
    let title_budget = width.saturating_sub(prefix_len + meta_len).max(12);
    let title = truncate_chars(&raw_title, title_budget);

    let title_style = if selected {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else if session.archived_at.is_some() {
        Style::default().fg(MUTED)
    } else {
        Style::default()
    };

    Line::from(vec![
        Span::styled(
            pointer,
            if selected {
                Style::default().fg(ACCENT).bold()
            } else {
                Style::default()
            },
        ),
        Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
        Span::styled(title, title_style),
        Span::styled(meta, Style::default().fg(MUTED)),
    ])
}

fn compact_timestamp(ts: &str) -> String {
    // ISO-8601 UTC `YYYY-MM-DDTHH:MM:SSZ` -> `MM-DD HH:MM`
    if ts.len() >= 16 && ts.as_bytes()[10] == b'T' {
        format!("{} {}", &ts[5..10], &ts[11..16])
    } else {
        sanitize(ts)
    }
}

fn compact_cwd(cwd: &str) -> String {
    let path = Path::new(cwd);
    let mut parts: Vec<&str> = path
        .iter()
        .filter_map(|p| p.to_str())
        .filter(|p| *p != "/")
        .collect();
    if parts.len() > 2 {
        parts = parts.split_off(parts.len() - 2);
        format!("…/{}", sanitize(&parts.join("/")))
    } else {
        sanitize(cwd)
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn modal_area(area: Rect) -> Rect {
    let width = area.width.saturating_sub(4).min(PANEL_WIDTH);
    let height = area.height.saturating_sub(4).clamp(8, 22).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};
    use rpi_protocol::{Sequence, SessionModelRef, Timestamp, Usage};
    use std::collections::BTreeMap;

    fn sample_session(id: &str, title: Option<&str>, cwd: &str, archived: bool) -> Session {
        let ts: Timestamp = "2026-12-18T10:30:00Z".parse().unwrap();
        Session {
            id: id.parse().unwrap(),
            title: title.map(str::to_owned),
            cwd: cwd.into(),
            status: SessionStatus::Idle,
            loaded: id == "ses_curr01",
            model: SessionModelRef {
                id: "anthropic/claude-sonnet-4-5".into(),
                provider: Some("anthropic".into()),
            },
            active_run_id: None,
            parent_session_id: None,
            record_seq: Sequence::new(3),
            event_seq: None,
            usage: Usage::default(),
            last_error: None,
            metadata: BTreeMap::new(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
            archived_at: archived.then_some(ts),
        }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn picker_navigation_scope_toggles_rename_archive_and_guarded_delete() {
        let current: SessionId = "ses_curr01".parse().unwrap();
        let other: SessionId = "ses_other2".parse().unwrap();
        let mut panel = SessionsPanel::default();
        panel.open(
            vec![
                sample_session("ses_curr01", Some("Current Work"), "/work/rpi", false),
                sample_session("ses_other2", Some("Auth Bugfix"), "/work/rpi", false),
            ],
            false,
            false,
        );
        assert!(panel.is_open());

        // Attempting to delete the active session is blocked with an inline notice.
        assert_eq!(
            panel.event(&key(KeyCode::Char('d')), &current),
            Action::Changed
        );
        assert!(
            panel
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Cannot delete"))
        );

        // Move down to `ses_other2` and trigger archive.
        assert_eq!(panel.event(&key(KeyCode::Down), &current), Action::Changed);
        assert_eq!(
            panel.event(&key(KeyCode::Char('x')), &current),
            Action::ArchiveSession {
                session_id: other.clone(),
                archived: true
            }
        );

        // Toggle global scope (`g`) and archived filter (`a`).
        assert_eq!(
            panel.event(&key(KeyCode::Char('g')), &current),
            Action::RefreshSessions {
                global: true,
                include_archived: false
            }
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('a')), &current),
            Action::RefreshSessions {
                global: true,
                include_archived: true
            }
        );

        // Inline rename updates title via RenameSession action.
        assert_eq!(
            panel.event(&key(KeyCode::Char('r')), &current),
            Action::Changed
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('!')), &current),
            Action::Changed
        );
        assert_eq!(
            panel.event(&key(KeyCode::Enter), &current),
            Action::RenameSession {
                session_id: other.clone(),
                title: "Auth Bugfix!".into()
            }
        );

        // Deleting a non-active session requires explicit y/Enter confirmation.
        assert_eq!(
            panel.event(&key(KeyCode::Char('d')), &current),
            Action::Changed
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('n')), &current),
            Action::Changed
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('d')), &current),
            Action::Changed
        );
        assert_eq!(
            panel.event(&key(KeyCode::Char('y')), &current),
            Action::DeleteSession(other.clone())
        );

        // Enter switches to selected session and closes panel.
        assert_eq!(
            panel.event(&key(KeyCode::Enter), &current),
            Action::ResumeSession(other)
        );
        assert!(!panel.is_open());
    }

    #[test]
    fn picker_renders_cleanly_in_normal_and_global_views() {
        let current: SessionId = "ses_curr01".parse().unwrap();
        let mut panel = SessionsPanel::default();
        panel.open(
            vec![
                sample_session(
                    "ses_curr01",
                    Some("Current Work"),
                    "/Users/dev/work/rpi",
                    false,
                ),
                sample_session("ses_other2", None, "/Users/dev/work/other-app", true),
            ],
            true,
            true,
        );

        let backend = TestBackend::new(100, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, &current, Path::new("/Users/dev/work/rpi")))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rendered: String = buffer
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(rendered.contains("All workspaces"));
        assert!(rendered.contains("Current Work"));
        assert!(rendered.contains("ses_other2"));
        assert!(rendered.contains("archived"));
    }
}
