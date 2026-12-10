//! Human-readable approval content shared by the terminal clients.
use rpi_protocol::{ApprovalDecision, ApprovalRequest, ApprovalScope, ToolOrigin};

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
    let action = match (&request.origin, request.name.as_str()) {
        (ToolOrigin::Builtin, "bash") => "Run shell command".into(),
        (ToolOrigin::Builtin, "write") => "Write file".into(),
        (ToolOrigin::Builtin, "edit") => "Edit file".into(),
        (ToolOrigin::Builtin, "read") => "Read file".into(),
        (ToolOrigin::Builtin, "ls" | "find" | "grep") => format!("Search with {}", request.name),
        (ToolOrigin::Mcp { server, tool, .. }, _) => format!("Call {server} / {tool}"),
        (ToolOrigin::Extension { name }, _) => format!("Call {} · extension {name}", request.name),
        _ => format!("Call {}", request.name),
    };
    clean(&action)
}

pub(crate) fn location(request: &ApprovalRequest) -> String {
    clean(&if let Some(path) = &request.target {
        // Outside-workspace targets remain absolute and conspicuous.
        match path.strip_prefix(&request.cwd) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
            _ => path.display().to_string(),
        }
    } else {
        format!("in {}", request.cwd.display())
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
        match request.name.as_str() {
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
        if request.target.is_some() {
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
    let mut choices = vec![(ApprovalDecision::Once, "Yes, allow once")];
    if let Some(scope) = &request.session_scope {
        let label = match scope {
            ApprovalScope::Path { .. } => {
                "Yes, allow this tool on this exact path for this session"
            }
            ApprovalScope::Command { .. } => "Yes, allow this exact command for this session",
            ApprovalScope::Arguments { .. } => {
                "Yes, allow this tool with these exact arguments for this session"
            }
        };
        choices.push((ApprovalDecision::Session, label));
    }
    choices.push((
        ApprovalDecision::Deny,
        "No, let the agent try another approach",
    ));
    choices
}

pub(crate) fn details(request: &ApprovalRequest) -> String {
    let json = serde_json::to_string_pretty(request).expect("serializable approval");
    clean(&json)
}

#[cfg(test)]
pub(crate) fn fixture() -> ApprovalRequest {
    serde_json::from_value(serde_json::json!({
        "request_id":"approval-1", "session_id":"s", "run_id":1, "entry_id":2,
        "call_id":"c", "name":"bash", "origin":{"kind":"builtin"},
        "arguments":{"command":"cargo test"}, "cwd":"/workspace", "target":null,
        "reason":"shell execution requires approval", "rule_id":null,
        "session_scope":{"kind":"command", "command":"cargo test"}, "expires_at_ms":null
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_literal_and_only_builtin_tools_get_special_presentation() {
        let mut request = fixture();
        request.name = "edit".into();
        request.target = Some("/outside/file.rs".into());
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
