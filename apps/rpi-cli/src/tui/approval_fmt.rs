//! Human-readable approval content shared by the terminal clients.
use rpi_protocol::{
    ApprovalDecision, ApprovalKind, ApprovalRequest, ApprovalScope, RiskLevelDto, ToolOrigin,
};
use std::path::Path;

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

pub(crate) fn title(request: &ApprovalRequest) -> String {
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
    if let Some(level) = request.risk_level {
        let level_label = match level {
            RiskLevelDto::Low => "LOW",
            RiskLevelDto::Medium => "MEDIUM",
            RiskLevelDto::High => "HIGH",
            RiskLevelDto::Critical => "CRITICAL",
        };
        if request.risk_badges.is_empty() {
            parts.push(format!("[{level_label}]"));
        } else {
            parts.push(format!(
                "[{level_label} · {}]",
                request.risk_badges.join(", ")
            ));
        }
    } else if !request.risk_badges.is_empty() {
        parts.push(format!("[{}]", request.risk_badges.join(", ")));
    }
    clean(&parts.join(" "))
}

pub(crate) fn location(request: &ApprovalRequest) -> String {
    clean(&if let Some(path) = &request.target_path {
        // Outside-workspace targets remain absolute and conspicuous.
        match Path::new(path).strip_prefix(Path::new(&request.cwd)) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
            _ => path.clone(),
        }
    } else {
        format!("in {}", request.cwd)
    })
}

/// Each row is a literal preview, with a marker for replacement fragments.
pub(crate) fn preview(request: &ApprovalRequest) -> Vec<(char, String)> {
    let mut rows = Vec::new();
    let mut consumed = Vec::new();
    let mut append = |key: &'static str, marker: char| {
        if let Some(text) = request.arguments.get(key).and_then(|value| value.as_str()) {
            consumed.push(key);
            rows.extend(
                clean(text)
                    .split('\n')
                    .map(|line| (marker, line.to_owned())),
            );
        }
    };
    if request.origin == ToolOrigin::Builtin {
        match request.tool_name.as_str() {
            "bash" => append("command", ' '),
            "write" => {
                rows.push((' ', "File contents (replaces existing contents):".into()));
                if let Some(text) = request
                    .arguments
                    .get("content")
                    .and_then(|value| value.as_str())
                {
                    consumed.push("content");
                    rows.extend(clean(text).split('\n').map(|line| (' ', line.to_owned())));
                }
            }
            "edit" => {
                append("old_text", '-');
                append("new_text", '+');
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

pub(crate) fn choices(request: &ApprovalRequest) -> Vec<(ApprovalDecision, &'static str)> {
    let mut choices = vec![(ApprovalDecision::AllowOnce, "Yes, allow once")];
    if request
        .allowed_decisions
        .contains(&ApprovalDecision::AllowSession)
        && let Some(scope) = &request.session_scope
    {
        let label = match scope {
            ApprovalScope::Path { .. } => {
                "Yes, allow this tool on this exact path for this session"
            }
            ApprovalScope::Command { .. } => "Yes, allow this exact command for this session",
            ApprovalScope::CommandPrefix { .. } => {
                "Yes, allow this command prefix for this session"
            }
            ApprovalScope::Directory { .. } => {
                "Yes, allow editing files in this directory for this session"
            }
            ApprovalScope::Arguments { .. } => {
                "Yes, allow this tool with these exact arguments for this session"
            }
            _ => "Yes, allow for this session",
        };
        choices.push((ApprovalDecision::AllowSession, label));
    }
    if request
        .allowed_decisions
        .contains(&ApprovalDecision::AllowAlways)
    {
        choices.push((
            ApprovalDecision::AllowAlways,
            "Yes, always allow (save to .rpi/policy.local.toml)",
        ));
    }
    choices.push((
        ApprovalDecision::Deny,
        "No, let the agent try another approach",
    ));
    if request
        .allowed_decisions
        .contains(&ApprovalDecision::DenyAlways)
    {
        choices.push((
            ApprovalDecision::DenyAlways,
            "No, always deny (save to .rpi/policy.local.toml)",
        ));
    }
    choices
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
        assert_eq!(title(&request), "Call edit");
        assert!(preview(&request).iter().all(|(marker, _)| *marker == ' '));
        assert!(
            preview(&request)
                .iter()
                .any(|(_, line)| line.contains("old_text"))
        );
    }
}
