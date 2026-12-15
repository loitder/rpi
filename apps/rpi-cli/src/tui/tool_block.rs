use super::transcript::{sanitize, wrap};
use ratatui::{
    style::{Color, Style},
    text::Line,
};
use rpi_protocol::{ContentPart, ItemId, ItemStatus, RunId};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ToolKey(pub ItemId);

#[derive(Clone, PartialEq)]
pub(super) struct ToolBlock {
    pub key: ToolKey,
    pub run_id: Option<RunId>,
    pub status: ItemStatus,
    pub tool_name: String,
    pub arguments: Map<String, Value>,
    pub output: Option<String>,
    pub metadata: Option<Map<String, Value>>,
    pub is_error: bool,
    pub active: bool,
}

/// Display deltas are disposable. Preserve bounded tails, never unbounded logs.
#[derive(Default)]
pub(super) struct LiveOutput {
    pub stdout: String,
    pub stderr: String,
    pub partial: bool,
}

/// Enough for useful live previews without retaining a command's complete output.
const LIVE_BYTES: usize = 64 * 1024;

impl LiveOutput {
    pub fn push(&mut self, update: &Value) {
        let Some(text) = update["text"].as_str() else {
            return;
        };
        let target = if update["stream"].as_str() == Some("stderr") {
            &mut self.stderr
        } else {
            &mut self.stdout
        };
        target.push_str(&sanitize(text));
        if target.len() > LIVE_BYTES {
            let mut start = target.len() - LIVE_BYTES;
            while !target.is_char_boundary(start) {
                start += 1;
            }
            target.drain(..start);
            self.partial = true;
        }
    }

    fn text(&self) -> String {
        match (self.stdout.is_empty(), self.stderr.is_empty()) {
            (true, _) => self.stderr.clone(),
            (_, true) => self.stdout.clone(),
            _ => format!("stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr),
        }
    }
}

pub(super) fn parts_text(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl ToolBlock {
    pub fn render(
        &self,
        width: u16,
        expanded: bool,
        live: Option<&LiveOutput>,
    ) -> Vec<Line<'static>> {
        let metadata = self.metadata.as_ref();
        let (symbol, label, color) = if metadata
            .is_some_and(|d| d.get("cancelled") == Some(&Value::Bool(true)))
            || self.status == ItemStatus::Cancelled
        {
            ("■", "Cancelled", Color::Yellow)
        } else if metadata.is_some_and(|d| d.get("timed_out") == Some(&Value::Bool(true))) {
            ("!", "Timed out", Color::Yellow)
        } else if self.status == ItemStatus::Denied {
            ("✗", "Denied", Color::Red)
        } else if self.status == ItemStatus::Failed || self.is_error {
            ("✗", "Error", Color::Red)
        } else if self.status == ItemStatus::Completed {
            ("✓", "Done", Color::Green)
        } else if self.status == ItemStatus::AwaitingApproval {
            ("?", "Awaiting approval", Color::Yellow)
        } else if live.is_some() {
            ("●", "Running", Color::Yellow)
        } else if self.active {
            ("○", "Preparing", Color::DarkGray)
        } else {
            ("?", "No result recorded", Color::Yellow)
        };
        let arrow = if expanded { "▾" } else { "▸" };
        let title = format!(
            "  {arrow} {symbol} {label} · {} · {}",
            self.tool_name,
            self.summary()
        );
        let title = sanitize(&title.replace('\n', " "));
        let (mut rows, hidden) = super::transcript::preview(&title, width, 1, false);
        if hidden > 0 {
            if width > 1 {
                rows = super::transcript::preview(&title, width - 1, 1, false).0;
                rows[0].push_span("…");
            } else {
                rows = vec![Line::from("…")];
            }
        }
        rows[0] = rows[0].clone().style(Style::default().fg(color));
        if !expanded {
            return rows;
        }
        let inner_width = width.saturating_sub(4).max(1);
        let arguments = serde_json::to_string_pretty(&self.arguments)
            .expect("tool arguments are serializable JSON");
        append(&mut rows, "Arguments:", inner_width, Color::DarkGray);
        append(&mut rows, &arguments, inner_width, Color::DarkGray);
        let output = self
            .output
            .clone()
            .or_else(|| live.map(LiveOutput::text))
            .unwrap_or_default();
        let output = sanitize(output.trim_end());
        let color = if self.is_error || self.status == ItemStatus::Denied {
            Color::Red
        } else {
            Color::DarkGray
        };
        if !output.is_empty() {
            append(&mut rows, &output, inner_width, color);
        }
        if live.is_some_and(|output| output.partial) && self.output.is_none() {
            append(
                &mut rows,
                "Live tail only; earlier output unavailable",
                inner_width,
                Color::Yellow,
            );
        }
        if let Some(details) = metadata {
            if let Some(exit) = details.get("exit_code").and_then(Value::as_i64) {
                append(&mut rows, &format!("Exit code: {exit}"), inner_width, color);
            }
            for (key, label) in [
                ("artifact", "Full output"),
                ("stdout_artifact", "Full stdout"),
                ("stderr_artifact", "Full stderr"),
            ] {
                if let Some(path) = details.get(key).and_then(Value::as_str) {
                    append(
                        &mut rows,
                        &format!("{label}: {path}"),
                        inner_width,
                        Color::Yellow,
                    );
                }
            }
            if details.get("truncation").and_then(|t| t.get("truncated"))
                == Some(&Value::Bool(true))
                || details.get("linesTruncated") == Some(&Value::Bool(true))
            {
                append(
                    &mut rows,
                    "Tool output was truncated; expanding shows retained content",
                    inner_width,
                    Color::Yellow,
                );
            }
            for key in [
                "matchLimitReached",
                "resultLimitReached",
                "entryLimitReached",
            ] {
                if let Some(limit) = details.get(key).and_then(Value::as_u64) {
                    append(
                        &mut rows,
                        &format!("Returned limit reached: {limit}; more results may exist"),
                        inner_width,
                        Color::Yellow,
                    );
                }
            }
        }
        rows
    }

    fn summary(&self) -> String {
        let args = &self.arguments;
        let string = |key: &str| args.get(key).and_then(Value::as_str);
        match self.tool_name.as_str() {
            "read" => {
                let path = string("path").unwrap_or("?");
                match (
                    args.get("offset").and_then(Value::as_u64),
                    args.get("limit").and_then(Value::as_u64),
                ) {
                    (Some(start), Some(limit)) => format!(
                        "{path}:{start}–{}",
                        start.saturating_add(limit).saturating_sub(1)
                    ),
                    (Some(start), None) => format!("{path}:{start}…"),
                    _ => path.into(),
                }
            }
            "edit" | "write" | "ls" => string("path").unwrap_or(".").into(),
            "bash" => string("command").unwrap_or("?").into(),
            "grep" | "find" => format!(
                "{} in {}",
                string("pattern").unwrap_or("?"),
                string("path").unwrap_or(".")
            ),
            _ => serde_json::to_string(args).expect("tool arguments are serializable JSON"),
        }
    }
}

fn append(rows: &mut Vec<Line<'static>>, text: &str, width: u16, color: Color) {
    for line in wrap(&sanitize(text), width) {
        let mut indented = Line::from("    ");
        indented.spans.extend(line.spans);
        rows.push(indented.style(Style::default().fg(color)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_tails_are_bounded_unicode_safe_and_keep_streams_separate() {
        let mut output = LiveOutput::default();
        output.push(&json!({"stream":"stdout","text":"界".repeat(LIVE_BYTES)}));
        output.push(&json!({"stream":"stderr","text":"ERROR\n"}));
        output.push(&json!({"stream":"stdout","text":"TAIL"}));
        assert!(output.stdout.len() <= LIVE_BYTES);
        assert!(output.stdout.ends_with("TAIL"));
        assert!(output.partial);
        assert_eq!(output.stderr, "ERROR\n");
        assert!(output.text().contains("stdout:"));
        assert!(output.text().contains("stderr:\nERROR"));
    }

    fn fixture() -> ToolBlock {
        ToolBlock {
            key: ToolKey(ItemId::try_new("itm_000001").unwrap()),
            run_id: Some(RunId::try_new("run_000001").unwrap()),
            status: ItemStatus::Failed,
            tool_name: "read".into(),
            arguments: json!({"path":"file"}).as_object().unwrap().clone(),
            output: Some("ACTIONABLE_ERROR".into()),
            metadata: None,
            is_error: true,
            active: false,
        }
    }

    fn text(rows: &[Line<'_>]) -> String {
        rows.iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn every_tool_and_status_collapses_to_one_line_even_with_metadata() {
        for name in [
            "read", "bash", "grep", "find", "write", "edit", "ls", "custom",
        ] {
            for (status, is_error, active, details, label) in [
                (ItemStatus::Denied, true, false, json!({}), "Denied"),
                (ItemStatus::Failed, true, false, json!({}), "Error"),
                (ItemStatus::Completed, false, false, json!({}), "Done"),
                (ItemStatus::InProgress, false, true, json!({}), "Preparing"),
                (
                    ItemStatus::AwaitingApproval,
                    false,
                    true,
                    json!({}),
                    "Awaiting approval",
                ),
                (
                    ItemStatus::InProgress,
                    false,
                    false,
                    json!({}),
                    "No result recorded",
                ),
                (
                    ItemStatus::Failed,
                    true,
                    false,
                    json!({"timed_out":true}),
                    "Timed out",
                ),
                (
                    ItemStatus::Cancelled,
                    true,
                    false,
                    json!({"cancelled":true}),
                    "Cancelled",
                ),
            ] {
                let mut tool = fixture();
                tool.tool_name = name.into();
                tool.status = status;
                tool.is_error = is_error;
                tool.active = active;
                tool.output = if matches!(
                    status,
                    ItemStatus::Completed
                        | ItemStatus::Failed
                        | ItemStatus::Denied
                        | ItemStatus::Cancelled
                ) {
                    Some("OUTPUT_MUST_BE_HIDDEN\nmore output".into())
                } else {
                    None
                };
                let mut metadata = json!({
                    "exit_code":7, "artifact":"/tmp/full-output",
                    "stdout_artifact":"/tmp/stdout", "stderr_artifact":"/tmp/stderr",
                    "truncation":{"truncated":true}, "linesTruncated":true,
                    "matchLimitReached":10, "resultLimitReached":20, "entryLimitReached":30
                })
                .as_object()
                .unwrap()
                .clone();
                metadata.extend(details.as_object().unwrap().clone());
                tool.metadata = Some(metadata);
                let rows = tool.render(80, false, None);
                assert_eq!(rows.len(), 1, "{name}: {label}");
                let title = text(&rows);
                assert!(title.starts_with("  ▸ "));
                assert!(title.contains(&format!("{label} · {name}")), "{title}");
                assert!(!title.contains("OUTPUT_MUST_BE_HIDDEN"), "{title}");
                assert!(!title.contains("/tmp/"), "{title}");
            }
        }
    }

    #[test]
    fn narrow_titles_keep_status_before_long_unicode_and_multiline_arguments() {
        let mut tool = fixture();
        tool.tool_name = "bash".into();
        tool.arguments = json!({"command":"你好 e\u{301} 👨‍👩‍👧‍👦 😀\n".repeat(100)})
            .as_object()
            .unwrap()
            .clone();
        for width in [1, 2, 8, 20, 40, 80] {
            let rows = tool.render(width, false, None);
            assert_eq!(rows.len(), 1, "width {width}");
            assert!(
                rows[0].width() <= usize::from(width),
                "width {width}: {}",
                text(&rows)
            );
            let title = text(&rows);
            assert!(title.ends_with('…'), "{title}");
            if width >= 20 {
                assert!(title.starts_with("  ▸ ✗ Error · bash"), "{title}");
            }
        }
    }

    #[test]
    fn expanding_reveals_retained_output_and_all_metadata() {
        let mut tool = fixture();
        tool.metadata = Some(
            json!({
                "exit_code":7, "artifact":"/tmp/full-output",
                "stdout_artifact":"/tmp/stdout", "stderr_artifact":"/tmp/stderr",
                "truncation":{"truncated":true},
                "matchLimitReached":10, "resultLimitReached":20, "entryLimitReached":30
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let expanded = text(&tool.render(100, true, None));
        for expected in [
            "▾",
            "Arguments:",
            "\"path\": \"file\"",
            "ACTIONABLE_ERROR",
            "Exit code: 7",
            "Full output: /tmp/full-output",
            "Full stdout: /tmp/stdout",
            "Full stderr: /tmp/stderr",
            "Tool output was truncated",
            "Returned limit reached: 10",
            "Returned limit reached: 20",
            "Returned limit reached: 30",
        ] {
            assert!(
                expanded.contains(expected),
                "missing {expected}: {expanded}"
            );
        }
        assert_eq!(tool.render(100, false, None).len(), 1);
    }

    #[test]
    fn live_output_is_only_visible_when_expanded_and_is_replaced_by_result() {
        let mut tool = fixture();
        tool.status = ItemStatus::InProgress;
        tool.is_error = false;
        tool.output = None;
        let mut live = LiveOutput {
            partial: true,
            ..LiveOutput::default()
        };
        live.push(&json!({"stream":"stdout","text":"LIVE_STDOUT"}));
        live.push(&json!({"stream":"stderr","text":"LIVE_STDERR"}));
        let collapsed = tool.render(100, false, Some(&live));
        assert_eq!(collapsed.len(), 1);
        assert!(text(&collapsed).contains("Running"));
        assert!(!text(&collapsed).contains("LIVE_"));
        let expanded = text(&tool.render(100, true, Some(&live)));
        for expected in [
            "stdout:\n",
            "LIVE_STDOUT",
            "stderr:\n",
            "LIVE_STDERR",
            "Live tail only",
        ] {
            assert!(
                expanded.contains(expected),
                "missing {expected}: {expanded}"
            );
        }
        tool.status = ItemStatus::Failed;
        tool.is_error = true;
        tool.output = fixture().output;
        let settled = text(&tool.render(100, true, Some(&live)));
        assert!(settled.contains("ACTIONABLE_ERROR"));
        assert!(!settled.contains("LIVE_"));
        assert!(!settled.contains("Live tail only"));
    }
}
