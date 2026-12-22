//! Interactive `/permissions` modal panel for managing mode, live session grants, and rules.
use super::{
    input::Action,
    transcript::sanitize,
    view::{ACCENT, MUTED, permission_mode_label},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap},
};
use ratatui_textarea::TextArea;
use rpi_protocol::{
    PermissionEffectDto, PermissionModeDto, SessionPermissionsView, WorkspaceTrustActionDto,
};

const PANEL_WIDTH: u16 = 104;

const MODE_OPTIONS: &[(PermissionModeDto, &str, &str)] = &[
    (
        PermissionModeDto::ReadOnly,
        "Read-only",
        "Inspect files & run read-only commands; blocks all writes (read-only sandbox)",
    ),
    (
        PermissionModeDto::Auto,
        "Auto",
        "Edit workspace & run sandboxed commands automatically; asks on external/sensitive ops",
    ),
    (
        PermissionModeDto::FullAccess,
        "Full Access",
        "Unrestricted access with no OS sandbox or prompts; explicit deny rules still apply",
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Mode,
    Grants,
    Rules,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Mode, Self::Grants, Self::Rules];

    fn next(self) -> Self {
        match self {
            Self::Mode => Self::Grants,
            Self::Grants => Self::Rules,
            Self::Rules => Self::Mode,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Mode => Self::Rules,
            Self::Grants => Self::Mode,
            Self::Rules => Self::Grants,
        }
    }
}

#[derive(Default)]
pub(super) struct PermissionsPanel {
    open: bool,
    tab: Tab,
    mode_selected: usize,
    grant_selected: usize,
    rules_scroll: u16,
    searching: bool,
    search: TextArea<'static>,
    notice: Option<String>,
}

impl PermissionsPanel {
    pub fn open(&mut self, view: &SessionPermissionsView) {
        self.open = true;
        self.notice = None;
        self.searching = false;
        self.search = TextArea::default();
        self.sync(view);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) -> bool {
        if self.open {
            self.open = false;
            self.searching = false;
            self.notice = None;
            true
        } else {
            false
        }
    }

    pub fn sync(&mut self, view: &SessionPermissionsView) {
        if let Some(pos) = MODE_OPTIONS
            .iter()
            .position(|(mode, _, _)| *mode == view.mode)
        {
            self.mode_selected = pos;
        }
        if view.session_grants.is_empty() {
            self.grant_selected = 0;
        } else {
            self.grant_selected = self.grant_selected.min(view.session_grants.len() - 1);
        }
    }

    pub fn event(&mut self, event: &Event, view: Option<&SessionPermissionsView>) -> Action {
        if !self.open {
            return Action::None;
        }
        if let Event::Mouse(mouse) = event {
            return match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.scroll_current(-3, view);
                    Action::Changed
                }
                MouseEventKind::ScrollDown => {
                    self.scroll_current(3, view);
                    Action::Changed
                }
                _ => Action::None,
            };
        }
        if let Event::Paste(text) = event {
            if self.searching && self.tab == Tab::Rules {
                let first = text.split(['\r', '\n']).next().unwrap_or_default();
                self.search.insert_str(sanitize(first));
                self.rules_scroll = 0;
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
        if key.code == KeyCode::Char('c') && control {
            self.close();
            return Action::Changed;
        }
        if self.searching && self.tab == Tab::Rules {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.search = TextArea::default();
                    self.rules_scroll = 0;
                    return Action::Changed;
                }
                KeyCode::Enter => {
                    self.searching = false;
                    return Action::Changed;
                }
                KeyCode::Char('\n' | '\r') => return Action::None,
                _ => {
                    self.search.input(*key);
                    self.rules_scroll = 0;
                    return Action::Changed;
                }
            }
        }

        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('q') && key.modifiers.is_empty())
        {
            self.close();
            return Action::Changed;
        }

        self.notice = None;
        match key.code {
            KeyCode::Tab | KeyCode::Right => {
                self.tab = self.tab.next();
                return Action::Changed;
            }
            KeyCode::BackTab | KeyCode::Left => {
                self.tab = self.tab.prev();
                return Action::Changed;
            }
            KeyCode::Char('1') if key.modifiers.is_empty() => {
                self.tab = Tab::Mode;
                return Action::Changed;
            }
            KeyCode::Char('2') if key.modifiers.is_empty() => {
                self.tab = Tab::Grants;
                return Action::Changed;
            }
            KeyCode::Char('3') if key.modifiers.is_empty() => {
                self.tab = Tab::Rules;
                return Action::Changed;
            }
            KeyCode::Char('r') if key.modifiers.is_empty() => {
                self.notice = Some("Refreshing permissions…".into());
                return Action::RefreshPermissions;
            }
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                self.scroll_current(-1, view);
                return Action::Changed;
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                self.scroll_current(1, view);
                return Action::Changed;
            }
            KeyCode::PageUp => {
                self.scroll_current(-6, view);
                return Action::Changed;
            }
            KeyCode::PageDown => {
                self.scroll_current(6, view);
                return Action::Changed;
            }
            _ => {}
        }

        let Some(view) = view else {
            return Action::None;
        };

        match self.tab {
            Tab::Mode => match key.code {
                KeyCode::Enter if key.modifiers.is_empty() => {
                    let (mode, _, _) = MODE_OPTIONS[self.mode_selected];
                    if mode == PermissionModeDto::FullAccess && !view.allow_full_access {
                        self.notice =
                            Some("Full Access is disabled by server policy ceiling.".into());
                        return Action::Changed;
                    }
                    return Action::SetPermissionMode(mode);
                }
                KeyCode::Char('t') if key.modifiers.is_empty() => {
                    let action = if view.workspace_trust == "trusted" {
                        WorkspaceTrustActionDto::Untrust
                    } else {
                        WorkspaceTrustActionDto::Trust
                    };
                    return Action::SetWorkspaceTrust(action);
                }
                _ => {}
            },
            Tab::Grants => match key.code {
                KeyCode::Char('d') | KeyCode::Backspace if key.modifiers.is_empty() => {
                    if let Some(grant) = view.session_grants.get(self.grant_selected) {
                        return Action::RevokeGrant(grant.id.clone());
                    }
                }
                KeyCode::Char('C') if !view.session_grants.is_empty() => {
                    return Action::ClearGrants;
                }
                _ => {}
            },
            Tab::Rules => {
                if key.code == KeyCode::Char('/') && key.modifiers.is_empty() {
                    self.searching = true;
                    return Action::Changed;
                }
            }
        }
        Action::None
    }

    fn scroll_current(&mut self, delta: isize, view: Option<&SessionPermissionsView>) {
        match self.tab {
            Tab::Mode => {
                let len = MODE_OPTIONS.len();
                self.mode_selected = self
                    .mode_selected
                    .saturating_add_signed(delta)
                    .min(len.saturating_sub(1));
            }
            Tab::Grants => {
                let len = view.map_or(0, |v| v.session_grants.len());
                if len > 0 {
                    self.grant_selected = self
                        .grant_selected
                        .saturating_add_signed(delta)
                        .min(len - 1);
                }
            }
            Tab::Rules => {
                self.rules_scroll = self.rules_scroll.saturating_add_signed(delta as i16);
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, view: Option<&SessionPermissionsView>) {
        if !self.open {
            return;
        }
        let screen = frame.area();
        let area = screen.inner(Margin::new(2, 1));
        let width = area.width.min(PANEL_WIDTH);
        let area = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y,
            width,
            area.height,
        );
        frame.render_widget(Clear, area);

        let title = view.map_or_else(
            || " Permissions ".to_owned(),
            |v| format!(" Permissions · {} ", sanitize(v.session_id.as_str())),
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .padding(Padding::horizontal(1))
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.width < 28 || inner.height < 10 {
            frame.render_widget(
                Paragraph::new("Resize to view permissions.\nEsc close"),
                inner,
            );
            return;
        }

        let Some(view) = view else {
            frame.render_widget(
                Paragraph::new("Loading permissions…\nEsc close").style(Style::default().fg(MUTED)),
                inner,
            );
            return;
        };

        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(self.notice.is_some())),
            Constraint::Length(1),
        ])
        .split(inner);

        frame.render_widget(Paragraph::new(self.tab_bar(view)), rows[0]);
        frame.render_widget(
            Paragraph::new("─".repeat(usize::from(rows[1].width)))
                .style(Style::default().fg(MUTED)),
            rows[1],
        );

        match self.tab {
            Tab::Mode => self.draw_mode_tab(frame, rows[2], view),
            Tab::Grants => self.draw_grants_tab(frame, rows[2], view),
            Tab::Rules => self.draw_rules_tab(frame, rows[2], view),
        }

        if let Some(notice) = &self.notice {
            frame.render_widget(
                Paragraph::new(sanitize(notice)).style(Style::default().fg(Color::Yellow)),
                rows[3],
            );
        }

        let footer = match self.tab {
            Tab::Mode => {
                if view.repo_policy_summary.is_some() {
                    "↑/↓ select · Enter apply mode · t toggle repo trust · Tab/1–3 switch · Esc close"
                } else {
                    "↑/↓ select · Enter apply mode · Tab/1–3 switch · r refresh · Esc close"
                }
            }
            Tab::Grants => {
                "↑/↓ select · d revoke · C clear all · Tab/1–3 switch tab · r refresh · Esc close"
            }
            Tab::Rules if self.searching => "Type filter · Enter apply · Esc clear search",
            Tab::Rules => {
                "↑/↓ PgUp/Dn scroll · / search · Tab/1–3 switch tab · r refresh · Esc close"
            }
        };
        frame.render_widget(
            Paragraph::new(footer).style(Style::default().fg(MUTED)),
            rows[4],
        );
    }

    fn tab_bar(&self, view: &SessionPermissionsView) -> Line<'static> {
        let mut spans = Vec::new();
        for (idx, tab) in Tab::ALL.iter().enumerate() {
            let label = match tab {
                Tab::Mode => "1 Mode".to_owned(),
                Tab::Grants => format!("2 Grants ({})", view.session_grants.len()),
                Tab::Rules => format!("3 Rules ({})", view.effective_rules.len()),
            };
            let active = *tab == self.tab;
            let text = if active {
                format!("[{label}]")
            } else {
                format!(" {label} ")
            };
            let style = if active {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED)
            };
            if idx > 0 {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(text, style));
        }
        Line::from(spans)
    }

    fn draw_mode_tab(&self, frame: &mut Frame, area: Rect, view: &SessionPermissionsView) {
        let (mode_label, mode_color, bold) = permission_mode_label(view.mode, false);
        let mode_style = if bold {
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(mode_color)
        };

        let sandbox_span = if view.sandbox_mode == "unrestricted" {
            Span::styled("unrestricted (no sandbox)", Style::default().fg(Color::Red))
        } else if view.sandbox_active {
            Span::styled(
                format!("{} (enforced)", sanitize(&view.sandbox_mode)),
                Style::default().fg(Color::Green),
            )
        } else {
            let suffix = view
                .sandbox_unavailable_reason
                .as_deref()
                .map(|r| format!(" (inactive: {})", sanitize(r)))
                .unwrap_or_else(|| " (inactive)".into());
            Span::styled(
                format!("{}{suffix}", sanitize(&view.sandbox_mode)),
                Style::default().fg(Color::Indexed(208)),
            )
        };

        let mut header_spans = vec![
            Span::styled("Active mode: ", Style::default().fg(MUTED)),
            Span::styled(mode_label, mode_style),
            Span::styled("  ·  OS Sandbox: ", Style::default().fg(MUTED)),
            sandbox_span,
        ];
        if view.repo_policy_summary.is_some() || view.ignored_untrusted_count > 0 {
            let trust_span = if view.workspace_trust == "trusted" {
                Span::styled("trusted", Style::default().fg(Color::Green))
            } else if view.ignored_untrusted_count > 0 {
                Span::styled(
                    format!(
                        "untrusted ({} repo rule(s) ignored)",
                        view.ignored_untrusted_count
                    ),
                    Style::default().fg(Color::Yellow),
                )
            } else {
                Span::styled("untrusted", Style::default().fg(MUTED))
            };
            header_spans.push(Span::styled(
                "  ·  Repo policy: ",
                Style::default().fg(MUTED),
            ));
            header_spans.push(trust_span);
        }

        let mut lines = vec![Line::from(header_spans), Line::default()];

        for (idx, (mode, name, desc)) in MODE_OPTIONS.iter().enumerate() {
            let selected = idx == self.mode_selected;
            let active = *mode == view.mode;
            let locked = *mode == PermissionModeDto::FullAccess && !view.allow_full_access;
            let prefix = if selected { "❯ " } else { "  " };
            let name_style = if locked {
                Style::default().fg(MUTED)
            } else if selected {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else if *mode == PermissionModeDto::FullAccess {
                Style::default().fg(Color::Red)
            } else {
                Style::default()
            };
            let mut spans = vec![
                Span::styled(format!("{prefix}{name:<12} "), name_style),
                Span::styled(*desc, Style::default().fg(MUTED)),
            ];
            if active {
                spans.push(Span::styled(
                    "  (active)",
                    Style::default().fg(Color::Green),
                ));
            }
            if locked {
                spans.push(Span::styled(
                    "  [disabled by server]",
                    Style::default().fg(Color::Red),
                ));
            }
            lines.push(Line::from(spans));
        }

        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }

    fn draw_grants_tab(&self, frame: &mut Frame, area: Rect, view: &SessionPermissionsView) {
        if view.session_grants.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "No live session grants.\nGrants created via \"Allow for this session\" appear here and can be revoked anytime.",
                )
                .style(Style::default().fg(MUTED))
                .wrap(Wrap { trim: false }),
                area,
            );
            return;
        }

        let lines: Vec<Line<'static>> = view
            .session_grants
            .iter()
            .enumerate()
            .map(|(idx, grant)| {
                let selected = idx == self.grant_selected;
                let prefix = if selected { "❯ " } else { "  " };
                let style = if selected {
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(format!("{prefix}{}", sanitize(&grant.summary)), style),
                    Span::styled(
                        format!("  ({})", sanitize(&grant.id)),
                        Style::default().fg(MUTED),
                    ),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }

    fn draw_rules_tab(&mut self, frame: &mut Frame, area: Rect, view: &SessionPermissionsView) {
        let query = self.search.lines().join("").trim().to_lowercase();
        let show_search = self.searching || !query.is_empty();
        let search_height = u16::from(show_search);
        let warning_height = u16::from(!view.shadowed_warnings.is_empty());
        let parts = Layout::vertical([
            Constraint::Length(search_height),
            Constraint::Length(warning_height),
            Constraint::Min(1),
        ])
        .split(area);

        if show_search {
            let bar =
                Layout::horizontal([Constraint::Length(9), Constraint::Min(1)]).split(parts[0]);
            frame.render_widget(
                Paragraph::new("Filter: ").style(Style::default().fg(ACCENT)),
                bar[0],
            );
            self.search.set_cursor_line_style(Style::default());
            self.search.set_cursor_style(if self.searching {
                Style::default().fg(ACCENT).add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            });
            frame.render_widget(&self.search, bar[1]);
        }

        if !view.shadowed_warnings.is_empty() {
            frame.render_widget(
                Paragraph::new(format!(
                    "! {} shadowed rule warning(s) detected",
                    view.shadowed_warnings.len()
                ))
                .style(Style::default().fg(Color::Yellow)),
                parts[1],
            );
        }

        let mut lines = Vec::new();
        for rule in &view.effective_rules {
            if !query.is_empty() {
                let hay = format!(
                    "{:?} {} {} {}",
                    rule.effect, rule.tier, rule.id, rule.summary
                )
                .to_lowercase();
                if !hay.contains(&query) {
                    continue;
                }
            }
            let (badge, color) = effect_badge(rule.effect);
            let mut spans = vec![
                Span::styled(
                    format!("[{badge:<5}] "),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({}, p={}) ", sanitize(&rule.tier), rule.priority),
                    Style::default().fg(MUTED),
                ),
                Span::raw(format!(
                    "{} — {}",
                    sanitize(&rule.id),
                    sanitize(&rule.summary)
                )),
            ];
            if let Some(shadow) = &rule.shadowed_by {
                spans.push(Span::styled(
                    format!(" [shadowed by {}]", sanitize(shadow)),
                    Style::default().fg(Color::Yellow),
                ));
            }
            lines.push(Line::from(spans));
        }

        if lines.is_empty() {
            lines.push(Line::styled(
                if query.is_empty() {
                    "No effective rules configured."
                } else {
                    "No rules match the current filter."
                },
                Style::default().fg(MUTED),
            ));
        }

        let content = Paragraph::new(lines).wrap(Wrap { trim: false });
        let count = content.line_count(parts[2].width.max(1));
        let max_scroll = count
            .saturating_sub(usize::from(parts[2].height))
            .min(usize::from(u16::MAX)) as u16;
        self.rules_scroll = self.rules_scroll.min(max_scroll);
        frame.render_widget(content.scroll((self.rules_scroll, 0)), parts[2]);
    }
}

fn effect_badge(effect: PermissionEffectDto) -> (&'static str, Color) {
    match effect {
        PermissionEffectDto::Allow => ("ALLOW", Color::Green),
        PermissionEffectDto::Ask => ("ASK", Color::Yellow),
        PermissionEffectDto::Deny => ("DENY", Color::Red),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};
    use rpi_protocol::{ApprovalScope, EffectiveRuleDto, SessionGrantDto, SessionId};

    fn fixture_view() -> SessionPermissionsView {
        SessionPermissionsView {
            session_id: SessionId::try_new("ses_01").unwrap(),
            live: true,
            mode: PermissionModeDto::Auto,
            sandbox_mode: "workspace-write".into(),
            sandbox_active: true,
            sandbox_unavailable_reason: None,
            workspace_trust: "trusted".into(),
            workspace_trust_known: true,
            ignored_untrusted_count: 0,
            repo_policy_summary: None,
            allow_full_access: false,
            effective_rules: vec![
                EffectiveRuleDto {
                    tier: "project_local".into(),
                    id: "allow_cargo".into(),
                    effect: PermissionEffectDto::Allow,
                    priority: 10,
                    summary: "bash: cargo test *".into(),
                    shadowed_by: None,
                },
                EffectiveRuleDto {
                    tier: "user_global".into(),
                    id: "deny_rm".into(),
                    effect: PermissionEffectDto::Deny,
                    priority: 100,
                    summary: "bash: rm -rf *".into(),
                    shadowed_by: None,
                },
            ],
            shadowed_warnings: Vec::new(),
            session_grants: vec![SessionGrantDto {
                id: "grt_1".into(),
                summary: "tool=bash (cmd_prefix=\"cargo test\")".into(),
                scope: ApprovalScope::CommandPrefix {
                    prefix: vec!["cargo".into(), "test".into()],
                },
                created_at: None,
            }],
        }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn mode_selection_respects_server_ceiling_and_grants_can_be_revoked() {
        let mut view = fixture_view();
        let mut panel = PermissionsPanel::default();
        panel.open(&view);
        assert!(panel.is_open());

        // Move from Auto (idx 1) down to FullAccess (idx 2), which is disabled when allow_full_access == false.
        panel.event(&key(KeyCode::Down), Some(&view));
        assert_eq!(
            panel.event(&key(KeyCode::Enter), Some(&view)),
            Action::Changed,
            "disabled FullAccess mode must not dispatch SetPermissionMode"
        );
        assert!(panel.notice.as_deref().unwrap().contains("disabled"));

        // When allowed, FullAccess dispatches cleanly.
        view.allow_full_access = true;
        assert_eq!(
            panel.event(&key(KeyCode::Enter), Some(&view)),
            Action::SetPermissionMode(PermissionModeDto::FullAccess)
        );

        // Move up to ReadOnly (idx 0) and apply.
        panel.event(&key(KeyCode::Up), Some(&view));
        panel.event(&key(KeyCode::Up), Some(&view));
        assert_eq!(
            panel.event(&key(KeyCode::Enter), Some(&view)),
            Action::SetPermissionMode(PermissionModeDto::ReadOnly)
        );

        // Switch to Grants tab and press 'd' to revoke grt_1.
        panel.event(&key(KeyCode::Tab), Some(&view));
        assert_eq!(
            panel.event(&key(KeyCode::Char('d')), Some(&view)),
            Action::RevokeGrant("grt_1".into())
        );

        // Switch to Rules tab and filter via '/'.
        panel.event(&key(KeyCode::Tab), Some(&view));
        panel.event(&key(KeyCode::Char('/')), Some(&view));
        panel.event(&Event::Paste("cargo".into()), Some(&view));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, Some(&view)))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("allow_cargo"));
        assert!(!rendered.contains("deny_rm"));
    }

    #[test]
    fn mode_tab_toggles_workspace_trust() {
        let view = fixture_view();
        let mut panel = PermissionsPanel::default();
        panel.open(&view);

        // 't' toggles trusted -> untrust.
        assert_eq!(
            panel.event(&key(KeyCode::Char('t')), Some(&view)),
            Action::SetWorkspaceTrust(WorkspaceTrustActionDto::Untrust)
        );
    }
}
