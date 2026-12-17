//! Lightweight line-level unified diff renderer for TUI approval previews.
use super::{
    approval_fmt::{clean, clean_single_line},
    view::MUTED,
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::{fs, path::Path};

const CONTEXT_LINES: usize = 3;
const MAX_DIFF_CELLS: usize = 250_000;
const MAX_DISK_PREVIEW_BYTES: u64 = 256 * 1024;
const MAX_RENDERED_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn split_lines(text: &str) -> Vec<String> {
    let cleaned = clean(text);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let trimmed = cleaned.strip_suffix('\n').unwrap_or(&cleaned);
    trimmed.split('\n').map(str::to_owned).collect()
}

fn diff_ops(old: &[String], new: &[String]) -> Vec<Op> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < old.len().saturating_sub(prefix)
        && suffix < new.len().saturating_sub(prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(old.len().max(new.len()));
    for i in 0..prefix {
        ops.push(Op::Equal(i, i));
    }

    let old_mid_end = old.len() - suffix;
    let new_mid_end = new.len() - suffix;
    let old_mid = &old[prefix..old_mid_end];
    let new_mid = &new[prefix..new_mid_end];

    if old_mid.is_empty() {
        for j in prefix..new_mid_end {
            ops.push(Op::Insert(j));
        }
    } else if new_mid.is_empty() {
        for i in prefix..old_mid_end {
            ops.push(Op::Delete(i));
        }
    } else if old_mid.len().saturating_mul(new_mid.len()) <= MAX_DIFF_CELLS {
        let rows = old_mid.len() + 1;
        let cols = new_mid.len() + 1;
        let mut lcs = vec![0u32; rows * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                lcs[i * cols + j] = if old_mid[i] == new_mid[j] {
                    lcs[(i + 1) * cols + (j + 1)] + 1
                } else {
                    lcs[(i + 1) * cols + j].max(lcs[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old_mid.len() && j < new_mid.len() {
            if old_mid[i] == new_mid[j] {
                ops.push(Op::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * cols + j] >= lcs[i * cols + (j + 1)] {
                ops.push(Op::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(Op::Insert(prefix + j));
                j += 1;
            }
        }
        while i < old_mid.len() {
            ops.push(Op::Delete(prefix + i));
            i += 1;
        }
        while j < new_mid.len() {
            ops.push(Op::Insert(prefix + j));
            j += 1;
        }
    } else {
        for i in prefix..old_mid_end {
            ops.push(Op::Delete(i));
        }
        for j in prefix..new_mid_end {
            ops.push(Op::Insert(j));
        }
    }

    for k in 0..suffix {
        ops.push(Op::Equal(old_mid_end + k, new_mid_end + k));
    }
    ops
}

fn gutter_width(old_len: usize, new_len: usize) -> usize {
    let max_line = old_len.max(new_len).max(1);
    max_line.to_string().len().max(2)
}

fn render_unified(path_label: &str, old: &[String], new: &[String]) -> Vec<Line<'static>> {
    let ops = diff_ops(old, new);
    let added = ops.iter().filter(|op| matches!(op, Op::Insert(_))).count();
    let removed = ops.iter().filter(|op| matches!(op, Op::Delete(_))).count();

    let mut lines = vec![Line::from(vec![
        Span::styled(
            clean_single_line(path_label),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        Span::styled(format!("+{added}"), Style::default().fg(Color::Green)),
        Span::raw(" "),
        Span::styled(format!("-{removed}"), Style::default().fg(Color::Red)),
    ])];

    let changed_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, Op::Equal(_, _))).then_some(idx))
        .collect();

    if changed_indices.is_empty() {
        lines.push(Line::styled(
            "  (no line changes)",
            Style::default().fg(MUTED),
        ));
        return lines;
    }

    // Group changed ops into unified hunks with CONTEXT_LINES padding.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for idx in changed_indices {
        let start = idx.saturating_sub(CONTEXT_LINES);
        let end = (idx + CONTEXT_LINES + 1).min(ops.len());
        if let Some(last) = hunks.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            hunks.push((start, end));
        }
    }

    let gw = gutter_width(old.len(), new.len());
    let mut emitted = 0usize;
    let mut truncated = 0usize;

    for (start, end) in hunks {
        let slice = &ops[start..end];
        let old_start = slice
            .iter()
            .find_map(|op| match *op {
                Op::Equal(o, _) | Op::Delete(o) => Some(o + 1),
                Op::Insert(_) => None,
            })
            .unwrap_or(1);
        let new_start = slice
            .iter()
            .find_map(|op| match *op {
                Op::Equal(_, n) | Op::Insert(n) => Some(n + 1),
                Op::Delete(_) => None,
            })
            .unwrap_or(1);
        let old_count = slice
            .iter()
            .filter(|op| matches!(op, Op::Equal(_, _) | Op::Delete(_)))
            .count();
        let new_count = slice
            .iter()
            .filter(|op| matches!(op, Op::Equal(_, _) | Op::Insert(_)))
            .count();

        if emitted >= MAX_RENDERED_LINES {
            truncated += slice.len();
            continue;
        }
        lines.push(Line::styled(
            format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"),
            Style::default().fg(Color::Cyan),
        ));
        emitted += 1;

        for op in slice {
            if emitted >= MAX_RENDERED_LINES {
                truncated += 1;
                continue;
            }
            let line = match *op {
                Op::Equal(o, n) => Line::from(vec![
                    Span::styled(
                        format!("{:>gw$} {:>gw$} │ ", o + 1, n + 1),
                        Style::default().fg(MUTED),
                    ),
                    Span::raw(format!(" {}", old[o])),
                ]),
                Op::Delete(o) => Line::from(vec![
                    Span::styled(
                        format!("{:>gw$} {:>gw$} │ ", o + 1, ""),
                        Style::default().fg(MUTED),
                    ),
                    Span::styled(format!("-{}", old[o]), Style::default().fg(Color::Red)),
                ]),
                Op::Insert(n) => Line::from(vec![
                    Span::styled(
                        format!("{:>gw$} {:>gw$} │ ", "", n + 1),
                        Style::default().fg(MUTED),
                    ),
                    Span::styled(format!("+{}", new[n]), Style::default().fg(Color::Green)),
                ]),
            };
            lines.push(line);
            emitted += 1;
        }
    }

    if truncated > 0 {
        lines.push(Line::styled(
            format!("… {truncated} more diff line(s) omitted"),
            Style::default().fg(MUTED),
        ));
    }

    lines
}

pub(crate) fn edit_preview(path_label: &str, old_text: &str, new_text: &str) -> Vec<Line<'static>> {
    let old = split_lines(old_text);
    let new = split_lines(new_text);
    render_unified(path_label, &old, &new)
}

pub(crate) fn write_preview(
    path_label: &str,
    disk_path: Option<&Path>,
    new_content: &str,
) -> Vec<Line<'static>> {
    let new_lines = split_lines(new_content);
    if let Some(path) = disk_path
        && let Ok(meta) = fs::metadata(path)
        && meta.is_file()
        && meta.len() <= MAX_DISK_PREVIEW_BYTES
        && let Ok(existing) = fs::read_to_string(path)
    {
        let old_lines = split_lines(&existing);
        return render_unified(path_label, &old_lines, &new_lines);
    }

    let total = new_lines.len();
    let mut lines = vec![Line::from(vec![
        Span::styled(
            clean_single_line(path_label),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        Span::styled(
            format!("New file · +{total}"),
            Style::default().fg(Color::Green),
        ),
    ])];
    let gw = gutter_width(0, total);
    for (idx, text) in new_lines.iter().take(MAX_RENDERED_LINES).enumerate() {
        lines.push(Line::from(vec![
            Span::styled(format!("{:>gw$} │ ", idx + 1), Style::default().fg(MUTED)),
            Span::styled(format!("+{text}"), Style::default().fg(Color::Green)),
        ]));
    }
    if total > MAX_RENDERED_LINES {
        lines.push(Line::styled(
            format!("… {} more line(s) omitted", total - MAX_RENDERED_LINES),
            Style::default().fg(MUTED),
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn edit_preview_renders_unified_hunks_with_line_numbers_and_counts() {
        let old = "line 1\nline 2\nline 3\nline 4\nline 5\n";
        let new = "line 1\nline 2\nchanged 3\nline 4\nline 5\nadded 6\n";
        let rendered = plain(&edit_preview("src/lib.rs", old, new));
        assert!(rendered.contains("src/lib.rs"));
        assert!(rendered.contains("+2 -1"));
        assert!(rendered.contains("@@ -1,5 +1,6 @@"));
        assert!(rendered.contains("-line 3"));
        assert!(rendered.contains("+changed 3"));
        assert!(rendered.contains("+added 6"));
    }

    #[test]
    fn write_preview_diffs_existing_disk_file_and_handles_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("demo.txt");
        fs::write(&existing, "alpha\nbeta\n").unwrap();
        let diff_out = plain(&write_preview(
            "demo.txt",
            Some(&existing),
            "alpha\ngamma\n",
        ));
        assert!(diff_out.contains("+1 -1"));
        assert!(diff_out.contains("-beta"));
        assert!(diff_out.contains("+gamma"));

        let missing = dir.path().join("fresh.txt");
        let new_out = plain(&write_preview("fresh.txt", Some(&missing), "one\ntwo\n"));
        assert!(new_out.contains("New file · +2"));
        assert!(new_out.contains("+one"));
        assert!(new_out.contains("+two"));
    }

    #[test]
    fn edit_preview_strips_terminal_control_sequences() {
        let rendered = plain(&edit_preview("a.rs", "old\n", "new\x1b[2J\n"));
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("+new[2J"));
    }
}
