//! One-time onboarding Workspace Trust gate modal shown on first visit to an unrecorded directory.
use super::{
    input::Action,
    transcript::sanitize,
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap},
};
use rpi_protocol::{SessionPermissionsView, WorkspaceTrustActionDto};
use std::path::{Path, PathBuf};

const CARD_WIDTH: u16 = 78;

#[derive(Debug, Default)]
pub(super) struct TrustPrompt {
    open: bool,
    dismissed: bool,
    selected: usize,
}

impl TrustPrompt {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Synchronizes onboarding visibility from the latest session permissions snapshot.
    ///
    /// Opens ONLY when the workspace has no recorded trust decision yet (`!workspace_trust_known`)
    /// AND the repository actually defines `.rpi/config.toml` trust-gated entries (allow rules,
    /// mode/sandbox overrides, MCP servers, or providers). Ordinary directories with no
    /// `.rpi/config.toml` open straight into chat with zero trust noise.
    pub fn sync(&mut self, view: &SessionPermissionsView) {
        let needs_prompt = !view.workspace_trust_known
            && view
                .repo_policy_summary
                .as_ref()
                .is_some_and(rpi_protocol::RepoPolicySummaryDto::has_trust_gated_entries);
        if !needs_prompt {
            self.open = false;
            if view.workspace_trust_known {
                self.dismissed = true;
            }
        } else if !self.dismissed {
            self.open = true;
        }
    }

    pub fn event(&mut self, event: &Event, cwd: &Path) -> Action {
        if !self.open {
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
            return Action::Cancel;
        }

        let options = build_options(cwd);
        if self.selected >= options.len() {
            self.selected = 0;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                self.selected = self.selected.saturating_sub(1);
                Action::Changed
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                self.selected = (self.selected + 1).min(options.len().saturating_sub(1));
                Action::Changed
            }
            KeyCode::Char('1') if key.modifiers.is_empty() => self.choose(&options, 0),
            KeyCode::Char('2') if key.modifiers.is_empty() => self.choose(&options, 1),
            KeyCode::Char('3') if key.modifiers.is_empty() => self.choose(&options, 2),
            KeyCode::Enter if key.modifiers.is_empty() => self.choose(&options, self.selected),
            KeyCode::Esc => {
                self.open = false;
                self.dismissed = true;
                Action::SetWorkspaceTrust(WorkspaceTrustActionDto::SessionUntrusted)
            }
            _ => Action::None,
        }
    }

    fn choose(&mut self, options: &[TrustOption], index: usize) -> Action {
        let Some(opt) = options.get(index) else {
            return Action::None;
        };
        self.selected = index;
        self.open = false;
        self.dismissed = true;
        Action::SetWorkspaceTrust(opt.action)
    }

    pub fn draw(&self, frame: &mut Frame, cwd: &Path, view: Option<&SessionPermissionsView>) {
        if !self.open {
            return;
        }
        let area = frame.area();
        let options = build_options(cwd);
        let mut lines = vec![
            Line::from(Span::styled(
                sanitize(&cwd.display().to_string()),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::default(),
            Line::from(Span::styled(
                "Trusting a folder enables repository .rpi/config.toml settings.",
                Style::default().fg(MUTED),
            )),
        ];

        if let Some(summary) = view.and_then(|v| v.repo_policy_summary.as_ref()) {
            let mut parts = Vec::new();
            if summary.allow_rule_count > 0 {
                let s = if summary.allow_rule_count == 1 {
                    ""
                } else {
                    "s"
                };
                parts.push(format!("{} allow rule{s}", summary.allow_rule_count));
            }
            if !summary.mode_relaxations.is_empty() {
                let n = summary.mode_relaxations.len();
                let s = if n == 1 { "" } else { "s" };
                parts.push(format!("{n} relaxation{s}"));
            }
            if !parts.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled(
                        "Detected .rpi/config.toml: ",
                        Style::default().fg(Color::Yellow),
                    ),
                    Span::styled(parts.join(", "), Style::default().fg(Color::Yellow).bold()),
                ]));
            }
        }

        lines.push(Line::default());
        for (idx, opt) in options.iter().enumerate() {
            let selected = idx == self.selected;
            let prefix = if selected { "❯ " } else { "  " };
            let style = if selected {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{prefix}{}. ", idx + 1), style),
                Span::styled(opt.label.clone(), style),
            ]));
        }

        lines.push(Line::default());
        let shortcut_range = if options.len() >= 3 { "1-3" } else { "1-2" };
        lines.push(Line::from(Span::styled(
            format!(
                "↑/↓ select · {shortcut_range} or Enter confirm · Esc continue untrusted for session"
            ),
            Style::default().fg(MUTED),
        )));

        let width = area.width.saturating_sub(4).clamp(36, CARD_WIDTH);
        let inner_width = width.saturating_sub(6).max(1);
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let wrapped_rows = paragraph.line_count(inner_width) as u16;
        let height = (wrapped_rows + 4).min(area.height.saturating_sub(2)).max(9);
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);

        frame.render_widget(Clear, popup);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .padding(Padding::new(2, 2, 1, 1))
            .title(Line::from(Span::styled(
                " Trust this workspace? ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        frame.render_widget(paragraph, inner);
    }
}

struct TrustOption {
    label: String,
    action: WorkspaceTrustActionDto,
}

fn non_root_parent(cwd: &Path) -> Option<PathBuf> {
    cwd.parent()
        .filter(|parent| parent.parent().is_some())
        .map(Path::to_path_buf)
}

fn build_options(cwd: &Path) -> Vec<TrustOption> {
    let mut options = vec![TrustOption {
        label: "Yes, trust this folder".into(),
        action: WorkspaceTrustActionDto::Trust,
    }];
    if let Some(parent) = non_root_parent(cwd) {
        options.push(TrustOption {
            label: format!(
                "Yes, trust parent folder ({})",
                sanitize(&parent.display().to_string())
            ),
            action: WorkspaceTrustActionDto::TrustParent,
        });
    }
    options.push(TrustOption {
        label: "No, continue in safe mode (untrusted)".into(),
        action: WorkspaceTrustActionDto::Untrust,
    });
    options
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use rpi_protocol::{PermissionModeDto, RepoPolicySummaryDto, SessionId};

    fn sample_view(
        known: bool,
        repo_policy: Option<RepoPolicySummaryDto>,
    ) -> SessionPermissionsView {
        SessionPermissionsView {
            session_id: SessionId::try_new("ses_trust_test").unwrap(),
            live: true,
            mode: PermissionModeDto::Auto,
            sandbox_mode: "workspace-write".into(),
            sandbox_active: true,
            sandbox_unavailable_reason: None,
            workspace_trust: "untrusted".into(),
            workspace_trust_known: known,
            ignored_untrusted_count: usize::from(repo_policy.is_some()),
            repo_policy_summary: repo_policy,
            allow_full_access: true,
            effective_rules: Vec::new(),
            shadowed_warnings: Vec::new(),
            session_grants: Vec::new(),
        }
    }

    fn trust_gated_repo() -> Option<RepoPolicySummaryDto> {
        Some(RepoPolicySummaryDto {
            allow_rule_count: 2,
            mode_relaxations: Vec::new(),
        })
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn opens_only_for_unknown_workspace_with_trust_gated_repo_policy() {
        // Ordinary directory without `.rpi/policy.toml` opens silently (zero noise).
        let mut prompt = TrustPrompt::default();
        prompt.sync(&sample_view(false, None));
        assert!(!prompt.is_open());

        // Repo `.rpi/policy.toml` with zero trust-gated entries also stays silent.
        let mut prompt = TrustPrompt::default();
        prompt.sync(&sample_view(
            false,
            Some(RepoPolicySummaryDto {
                allow_rule_count: 0,
                mode_relaxations: Vec::new(),
            }),
        ));
        assert!(!prompt.is_open());

        // Known workspace with trust-gated repo policy stays silent.
        let mut prompt = TrustPrompt::default();
        prompt.sync(&sample_view(true, trust_gated_repo()));
        assert!(!prompt.is_open());

        // Unknown workspace WITH trust-gated `.rpi/policy.toml` opens and emits trust actions.
        let mut prompt = TrustPrompt::default();
        prompt.sync(&sample_view(false, trust_gated_repo()));
        assert!(prompt.is_open());

        let cwd = Path::new("/Users/alice/workspace/rpi");
        assert_eq!(
            prompt.event(&key(KeyCode::Char('2')), cwd),
            Action::SetWorkspaceTrust(WorkspaceTrustActionDto::TrustParent)
        );
        assert!(!prompt.is_open());
    }

    #[test]
    fn esc_continues_session_untrusted_without_reopening() {
        let mut prompt = TrustPrompt::default();
        prompt.sync(&sample_view(false, trust_gated_repo()));
        assert!(prompt.is_open());

        let cwd = Path::new("/Users/alice/workspace/rpi");
        assert_eq!(
            prompt.event(&key(KeyCode::Esc), cwd),
            Action::SetWorkspaceTrust(WorkspaceTrustActionDto::SessionUntrusted)
        );
        assert!(!prompt.is_open());

        // Subsequent refreshes before server acknowledges do not reopen a dismissed modal.
        prompt.sync(&sample_view(false, trust_gated_repo()));
        assert!(!prompt.is_open());
    }
}
