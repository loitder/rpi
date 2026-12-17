//! Human-readable approval content shared by the terminal clients.
use super::{
    diff,
    view::{ACCENT, MUTED},
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use rpi_protocol::{
    ApprovalDecision, ApprovalKind, ApprovalRequest, ApprovalScope, RiskLevelDto, ToolOrigin,
};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApprovalChoice {
    pub decision: ApprovalDecision,
    pub label: String,
    pub inline_feedback: bool,
}

pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' => Some(c),
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

pub(crate) fn clean_single_line(text: &str) -> String {
    clean(text).replace('\n', " ")
}

fn compact(text: &str, max_chars: usize) -> String {
    let single = clean_single_line(text);
    let trimmed = single.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn relativize(path: &str, cwd: &str) -> String {
    clean_single_line(&match Path::new(path).strip_prefix(Path::new(cwd)) {
        Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
        _ => path.to_owned(),
    })
}

pub(crate) fn risk_color(request: &ApprovalRequest) -> Color {
    match request.risk_level {
        Some(RiskLevelDto::Critical) => Color::Red,
        Some(RiskLevelDto::High) => Color::Indexed(208),
        Some(RiskLevelDto::Medium) => Color::Yellow,
        Some(RiskLevelDto::Low) | None => ACCENT,
    }
}

pub(crate) fn risk_badge(request: &ApprovalRequest) -> Option<(String, Color)> {
    let color = risk_color(request);
    if let Some(level) = request.risk_level {
        let level_label = match level {
            RiskLevelDto::Low => "LOW",
            RiskLevelDto::Medium => "MEDIUM",
            RiskLevelDto::High => "HIGH",
            RiskLevelDto::Critical => "CRITICAL",
        };
        let label = if request.risk_badges.is_empty() {
            level_label.to_owned()
        } else {
            format!("{level_label} · {}", request.risk_badges.join(", "))
        };
        Some((clean_single_line(&label), color))
    } else if !request.risk_badges.is_empty() {
        Some((clean_single_line(&request.risk_badges.join(", ")), color))
    } else {
        None
    }
}

pub(crate) fn kind_banner(request: &ApprovalRequest) -> Option<&'static str> {
    match request.kind {
        ApprovalKind::SandboxEscalation => {
            Some("Sandbox escalation · re-runs once outside the OS sandbox")
        }
        ApprovalKind::WorkspaceTrust => {
            Some("Workspace trust · enables repository .rpi/policy.toml and hooks")
        }
        _ => None,
    }
}

pub(crate) fn action_title(request: &ApprovalRequest) -> String {
    let base = match request.kind {
        ApprovalKind::SandboxEscalation => "Sandbox escalation requested".into(),
        ApprovalKind::WorkspaceTrust => "Trust workspace policy".into(),
        _ => match (&request.origin, request.tool_name.as_str()) {
            (ToolOrigin::Builtin, "bash") => "Run shell command".into(),
            (ToolOrigin::Builtin, "write") => "Write file".into(),
            (ToolOrigin::Builtin, "edit") => "Edit file".into(),
            (ToolOrigin::Builtin, "read") => "Read file".into(),
            (ToolOrigin::Builtin, "ls" | "find" | "grep") => {
                format!("Search with {}", request.tool_name)
            }
            (ToolOrigin::Mcp { server, tool, .. }, _) => format!("Call {server} / {tool}"),
            (ToolOrigin::Extension { name }, _) => {
                format!("Call {} · extension {name}", request.tool_name)
            }
            _ => format!("Call {}", request.tool_name),
        },
    };
    let mut parts = Vec::new();
    if let Some(label) = &request.agent_label
        && !label.trim().is_empty()
    {
        parts.push(label.trim().to_owned());
    }
    parts.push(base);
    clean_single_line(&parts.join(" "))
}

pub(crate) fn title_line(request: &ApprovalRequest) -> Line<'static> {
    let mut spans = vec![Span::styled(
        action_title(request),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if let Some((badge, color)) = risk_badge(request) {
        spans.push(Span::raw(" "));
        let badge_style = if request.risk_level == Some(RiskLevelDto::Critical) {
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(color).add_modifier(Modifier::BOLD)
        };
        spans.push(Span::styled(format!("[{badge}]"), badge_style));
    }
    Line::from(spans)
}

pub(crate) fn location(request: &ApprovalRequest) -> String {
    if let Some(path) = &request.target_path {
        relativize(path, &request.cwd)
    } else {
        clean_single_line(&format!("in {}", request.cwd))
    }
}

pub(crate) fn reason(request: &ApprovalRequest) -> Option<String> {
    let trimmed = clean_single_line(request.reason.trim());
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rule_id) = &request.rule_id
        && !rule_id.trim().is_empty()
    {
        Some(format!("{trimmed} ({})", clean_single_line(rule_id.trim())))
    } else {
        Some(trimmed)
    }
}

pub(crate) fn subtitle_line(request: &ApprovalRequest) -> Line<'static> {
    let mut spans = vec![Span::styled(location(request), Style::default().fg(MUTED))];
    if let Some(why) = reason(request) {
        spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
        spans.push(Span::styled(why, Style::default().fg(Color::Reset)));
    }
    Line::from(spans)
}

pub(crate) fn scope_summary(request: &ApprovalRequest) -> Option<String> {
    let scope = request.session_scope.as_ref()?;
    match scope {
        ApprovalScope::CommandPrefix { prefix } if !prefix.is_empty() => {
            Some(format!("`{} *`", compact(&prefix.join(" "), 44)))
        }
        ApprovalScope::Command { command } => Some(format!("`{}`", compact(command, 44))),
        ApprovalScope::Directory { path } => Some(format!(
            "`{}/**`",
            compact(&relativize(path, &request.cwd), 44)
        )),
        ApprovalScope::Path { path } => Some(format!(
            "`{}`",
            compact(&relativize(path, &request.cwd), 44)
        )),
        ApprovalScope::Arguments { .. } => Some(format!(
            "`{}` with exact arguments",
            clean_single_line(&request.tool_name)
        )),
        _ => None,
    }
}

pub(crate) fn has_deny_always(request: &ApprovalRequest) -> bool {
    request
        .allowed_decisions
        .contains(&ApprovalDecision::DenyAlways)
}

pub(crate) fn choices(request: &ApprovalRequest) -> Vec<ApprovalChoice> {
    let mut choices = vec![ApprovalChoice {
        decision: ApprovalDecision::AllowOnce,
        label: "Yes, allow once".into(),
        inline_feedback: false,
    }];
    if request
        .allowed_decisions
        .contains(&ApprovalDecision::AllowSession)
        && let Some(scope) = &request.session_scope
    {
        let label = match scope {
            ApprovalScope::Path { .. } => {
                let target = scope_summary(request).unwrap_or_else(|| "this exact path".into());
                format!(
                    "Yes, allow `{}` on {target} for this session",
                    clean_single_line(&request.tool_name)
                )
            }
            ApprovalScope::Command { .. } => {
                let target = scope_summary(request).unwrap_or_else(|| "this command".into());
                format!("Yes, allow {target} for this session")
            }
            ApprovalScope::CommandPrefix { .. } => {
                let target = scope_summary(request).unwrap_or_else(|| "this command prefix".into());
                format!("Yes, allow {target} for this session")
            }
            ApprovalScope::Directory { .. } => {
                let target = scope_summary(request).unwrap_or_else(|| "this directory".into());
                format!("Yes, allow editing {target} for this session")
            }
            ApprovalScope::Arguments { .. } => {
                let target =
                    scope_summary(request).unwrap_or_else(|| "these exact arguments".into());
                format!("Yes, allow {target} for this session")
            }
            _ => "Yes, allow for this session".into(),
        };
        choices.push(ApprovalChoice {
            decision: ApprovalDecision::AllowSession,
            label,
            inline_feedback: false,
        });
    }
    if request
        .allowed_decisions
        .contains(&ApprovalDecision::AllowAlways)
    {
        let label = if let Some(scope) = scope_summary(request) {
            format!("Yes, always allow {scope} (.rpi/policy.local.toml)")
        } else {
            "Yes, always allow (save to .rpi/policy.local.toml)".into()
        };
        choices.push(ApprovalChoice {
            decision: ApprovalDecision::AllowAlways,
            label,
            inline_feedback: false,
        });
    }
    choices.push(ApprovalChoice {
        decision: ApprovalDecision::Deny,
        label: "No, tell rpi what to do instead…".into(),
        inline_feedback: true,
    });
    choices
}

fn append_arg(
    request: &ApprovalRequest,
    key: &'static str,
    marker: char,
    consumed: &mut Vec<&'static str>,
    rows: &mut Vec<(char, String)>,
) {
    if let Some(text) = request.arguments.get(key).and_then(|value| value.as_str()) {
        consumed.push(key);
        rows.extend(
            clean(text)
                .split('\n')
                .map(|line| (marker, line.to_owned())),
        );
    }
}

/// Each row is a literal preview, with a marker for replacement fragments.
pub(crate) fn preview(request: &ApprovalRequest) -> Vec<(char, String)> {
    let mut rows = Vec::new();
    let mut consumed = Vec::new();
    if request.origin == ToolOrigin::Builtin {
        match request.tool_name.as_str() {
            "bash" => {
                if let Some(desc) = request
                    .arguments
                    .get("description")
                    .and_then(|value| value.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    consumed.push("description");
                    rows.push(('#', clean_single_line(desc)));
                }
                append_arg(request, "command", '$', &mut consumed, &mut rows);
            }
            "write" => {
                rows.push(('#', "File contents (replaces existing contents):".into()));
                if let Some(text) = request
                    .arguments
                    .get("content")
                    .and_then(|value| value.as_str())
                {
                    consumed.push("content");
                    rows.extend(clean(text).split('\n').map(|line| ('+', line.to_owned())));
                }
            }
            "edit" => {
                append_arg(request, "old_text", '-', &mut consumed, &mut rows);
                append_arg(request, "new_text", '+', &mut consumed, &mut rows);
            }
            _ => {}
        }
        if request.target_path.is_some() {
            consumed.push("path");
        }
    }
    let remaining: serde_json::Map<_, _> = request
        .arguments
        .iter()
        .filter(|(key, _)| !consumed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !remaining.is_empty() {
        let json = serde_json::to_string_pretty(&remaining).expect("serializable arguments");
        rows.extend(clean(&json).split('\n').map(|line| (' ', line.to_owned())));
    }
    if rows.is_empty() {
        rows.push((' ', "No arguments".into()));
    }
    rows
}

pub(crate) fn preview_lines(request: &ApprovalRequest) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(banner) = kind_banner(request) {
        lines.push(Line::styled(
            banner,
            Style::default()
                .fg(risk_color(request))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if request.origin == ToolOrigin::Builtin {
        match request.tool_name.as_str() {
            "edit" => {
                if let (Some(old), Some(new)) = (
                    request.arguments.get("old_text").and_then(|v| v.as_str()),
                    request.arguments.get("new_text").and_then(|v| v.as_str()),
                ) {
                    let path_label = location(request);
                    lines.extend(diff::edit_preview(&path_label, old, new));
                    append_remaining_json(request, &["old_text", "new_text", "path"], &mut lines);
                    return lines;
                }
            }
            "write" => {
                if let Some(content) = request.arguments.get("content").and_then(|v| v.as_str()) {
                    let path_label = location(request);
                    let disk_path = request.target_path.as_deref().map(Path::new);
                    lines.extend(diff::write_preview(&path_label, disk_path, content));
                    append_remaining_json(request, &["content", "path"], &mut lines);
                    return lines;
                }
            }
            _ => {}
        }
    }
    for (marker, text) in preview(request) {
        let line = match marker {
            '-' => Line::styled(format!("- {text}"), Style::default().fg(Color::Red)),
            '+' => Line::styled(format!("+ {text}"), Style::default().fg(Color::Green)),
            '#' => Line::styled(text, Style::default().fg(MUTED)),
            '$' => Line::from(vec![
                Span::styled("$ ", Style::default().fg(MUTED)),
                Span::raw(text),
            ]),
            _ => Line::raw(format!("  {text}")),
        };
        lines.push(line);
    }
    lines
}

fn append_remaining_json(
    request: &ApprovalRequest,
    consumed: &[&str],
    lines: &mut Vec<Line<'static>>,
) {
    let remaining: serde_json::Map<_, _> = request
        .arguments
        .iter()
        .filter(|(key, _)| !consumed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !remaining.is_empty() {
        let json = serde_json::to_string_pretty(&remaining).expect("serializable arguments");
        for row in clean(&json).split('\n') {
            lines.push(Line::styled(format!("  {row}"), Style::default().fg(MUTED)));
        }
    }
}

pub(crate) fn details(request: &ApprovalRequest) -> String {
    let json = serde_json::to_string_pretty(request).expect("serializable approval");
    clean(&json)
}

#[cfg(test)]
pub(crate) fn fixture() -> ApprovalRequest {
    serde_json::from_value(serde_json::json!({
        "id": "apr_01",
        "sessionId": "ses_01",
        "runId": "run_000001",
        "stepIndex": 1,
        "itemId": "itm_000002",
        "callId": "c",
        "kind": "command_execution",
        "toolName": "bash",
        "origin": {"kind": "builtin"},
        "arguments": {"command": "cargo test"},
        "cwd": "/workspace",
        "targetPath": null,
        "reason": "shell execution requires approval",
        "ruleId": null,
        "sessionScope": {"kind": "command", "command": "cargo test"},
        "allowedDecisions": ["allow_once", "allow_session", "deny", "cancel_run"],
        "status": "pending",
        "createdAt": "2026-12-15T10:00:00.000Z",
        "expiresAt": null
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_literal_and_only_builtin_tools_get_special_presentation() {
        let mut request = fixture();
        request.tool_name = "edit".into();
        request.target_path = Some("/outside/file.rs".into());
        request.arguments = serde_json::from_value(serde_json::json!({
            "path":"/outside/file.rs", "old_text":"before\n", "new_text":"after\u{1b}[2J"
        }))
        .unwrap();
        assert_eq!(location(&request), "/outside/file.rs");
        let rows = preview(&request);
        assert!(rows.contains(&('-', "before".into())));
        assert!(rows.contains(&('+', "after[2J".into())));
        request.origin = ToolOrigin::Dynamic;
        assert_eq!(action_title(&request), "Call edit");
        assert!(preview(&request).iter().all(|(marker, _)| *marker == ' '));
        assert!(
            preview(&request)
                .iter()
                .any(|(_, line)| line.contains("old_text"))
        );
    }

    #[test]
    fn choices_surface_exact_scope_and_reason() {
        let mut request = fixture();
        request.session_scope = Some(ApprovalScope::CommandPrefix {
            prefix: vec!["cargo".into(), "test".into()],
        });
        request
            .allowed_decisions
            .push(ApprovalDecision::AllowAlways);
        request.allowed_decisions.push(ApprovalDecision::DenyAlways);
        request.rule_id = Some("ask_shell".into());

        assert_eq!(
            reason(&request).as_deref(),
            Some("shell execution requires approval (ask_shell)")
        );
        let list = choices(&request);
        assert_eq!(list.len(), 4);
        assert!(list[1].label.contains("`cargo test *`"));
        assert!(list[2].label.contains("`cargo test *`"));
        assert!(list[2].label.contains(".rpi/policy.local.toml"));
        assert!(list[3].inline_feedback);
        assert!(has_deny_always(&request));
    }
}
