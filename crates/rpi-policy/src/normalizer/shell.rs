//! Panic-free, depth-bounded POSIX/Bash recursive-descent shell parser and safety extractor.
//!
//! Extracts all simple subcommands (across pipelines, lists, subshells, control flow, command
//! substitutions, backticks, and process substitutions), synthesizes [`ToolAction::FileWrite`]
//! actions for output redirections, strips transparent wrappers (`env`, `time`, `nice`,
//! `timeout`, `nohup`), recursively parses static nested shells (`sh -c`, `bash -c`, `zsh -c`),
//! marks dynamic execution (`eval`, `source`, `.`, `xargs`, dynamic `bash -c "$CMD"`) as
//! [`ParseStatus::Ambiguous`], and flags dangerous command options (`git -c`, `find -exec`,
//! `tar --checkpoint-action`, `sed -i`, `awk system()`).

use crate::{
    model::{ParseStatus, ParsedCommand, ToolAction, WriteOpKind},
    normalizer::{NormalizeContext, path},
};
use std::path::Path;

/// Maximum input shell command length in bytes before failing closed as [`ParseStatus::Ambiguous`].
pub const MAX_COMMAND_BYTES: usize = 256 * 1024;

/// Maximum recursion nesting depth (subshells, command substitutions, nested `sh -c`, wrappers).
pub const MAX_PARSE_DEPTH: usize = 64;

/// Maximum number of extracted subcommands before failing closed as [`ParseStatus::Ambiguous`].
pub const MAX_SUBCOMMANDS: usize = 512;

/// Normalizes a raw shell command string into a [`ToolAction::ShellExec`].
#[must_use]
pub fn normalize_shell_command(raw_command: &str, ctx: &NormalizeContext) -> ToolAction {
    let cwd = if ctx.cwd.as_os_str().is_empty() {
        ctx.workspace_root.clone()
    } else {
        ctx.cwd.clone()
    };

    if raw_command.len() > MAX_COMMAND_BYTES {
        return ToolAction::ShellExec {
            raw_command: raw_command.chars().take(256).collect(),
            cwd,
            subcommands: Vec::new(),
            synthetic_writes: Vec::new(),
            parse_status: ParseStatus::Ambiguous {
                reason: format!(
                    "command length ({} bytes) exceeds maximum limit ({MAX_COMMAND_BYTES} bytes)",
                    raw_command.len()
                ),
            },
        };
    }

    let mut state = ParserState {
        ctx,
        subcommands: Vec::new(),
        synthetic_writes: Vec::new(),
        ambiguous_reason: None,
    };

    let chars: Vec<char> = raw_command.chars().collect();
    let mut pos = 0;
    parse_script(&chars, &mut pos, StopAt::Eof, 0, &mut state);

    let parse_status = match state.ambiguous_reason {
        Some(reason) => ParseStatus::Ambiguous { reason },
        None => ParseStatus::Exact,
    };

    ToolAction::ShellExec {
        raw_command: raw_command.to_owned(),
        cwd,
        subcommands: state.subcommands,
        synthetic_writes: state.synthetic_writes,
        parse_status,
    }
}

struct ParserState<'a> {
    ctx: &'a NormalizeContext,
    subcommands: Vec<ParsedCommand>,
    synthetic_writes: Vec<ToolAction>,
    ambiguous_reason: Option<String>,
}

impl ParserState<'_> {
    fn mark_ambiguous(&mut self, reason: impl Into<String>) {
        if self.ambiguous_reason.is_none() {
            self.ambiguous_reason = Some(reason.into());
        }
    }

    fn push_subcommand(&mut self, cmd: ParsedCommand) {
        if self.subcommands.len() >= MAX_SUBCOMMANDS {
            self.mark_ambiguous(format!(
                "command exceeds maximum extracted subcommand limit ({MAX_SUBCOMMANDS})"
            ));
            return;
        }
        self.subcommands.push(cmd);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopAt {
    Eof,
    CloseParen,
    CloseBrace,
    Backtick,
}

#[derive(Debug, Clone)]
struct ParsedWord {
    raw: String,
    value: String,
    is_static_literal: bool,
    has_expansion: bool,
    was_quoted: bool,
}

fn parse_script(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    state: &mut ParserState<'_>,
) {
    if depth > MAX_PARSE_DEPTH {
        state.mark_ambiguous(format!(
            "shell nesting depth exceeds maximum limit ({MAX_PARSE_DEPTH})"
        ));
        return;
    }

    let mut open_if: usize = 0;
    let mut open_loop: usize = 0;

    loop {
        skip_inline_ws(chars, pos);

        if *pos >= chars.len() {
            if stop != StopAt::Eof {
                state.mark_ambiguous(match stop {
                    StopAt::CloseParen => "unterminated subshell or command substitution `(`",
                    StopAt::CloseBrace => "unterminated brace group `{`",
                    StopAt::Backtick => "unterminated backtick command substitution",
                    StopAt::Eof => unreachable!(),
                });
            }
            break;
        }

        let ch = chars[*pos];

        // Check closing delimiters for nested contexts.
        match stop {
            StopAt::CloseParen if ch == ')' => {
                *pos += 1;
                break;
            }
            StopAt::CloseBrace if ch == '}' => {
                *pos += 1;
                break;
            }
            StopAt::Backtick if ch == '`' => {
                *pos += 1;
                break;
            }
            _ => {}
        }

        // Skip comments through end of line.
        if ch == '#' {
            while *pos < chars.len() && chars[*pos] != '\n' {
                *pos += 1;
            }
            continue;
        }

        // Skip statement separators / connectors.
        if consume_separator(chars, pos) {
            continue;
        }

        // Subshell `( ... )`.
        if ch == '(' {
            *pos += 1;
            parse_script(chars, pos, StopAt::CloseParen, depth + 1, state);
            continue;
        }

        // Unexpected closing parenthesis outside a subshell.
        if ch == ')' {
            state.mark_ambiguous("unexpected closing parenthesis `)`");
            *pos += 1;
            continue;
        }

        // Parse one simple command or control-flow clause.
        let cmd_start = *pos;
        let Some(first_word) =
            peek_or_parse_control(chars, pos, stop, depth, &mut open_if, &mut open_loop, state)
        else {
            // Control keyword handled, or separator hit. Ensure forward progress.
            if *pos == cmd_start && *pos < chars.len() {
                state.mark_ambiguous(format!("unexpected shell token `{}`", chars[*pos]));
                *pos += 1;
            }
            continue;
        };

        // Check for POSIX function definition `name() { ... }`.
        skip_inline_ws(chars, pos);
        if !first_word.was_quoted
            && *pos + 1 < chars.len()
            && chars[*pos] == '('
            && chars[*pos + 1] == ')'
        {
            *pos += 2;
            continue;
        }

        // Collect remaining words and redirections of this simple command.
        let mut words = vec![first_word];
        collect_simple_command_tail(chars, pos, stop, depth, &mut words, state);
        let cmd_raw: String = chars[cmd_start..*pos].iter().collect();
        finalize_simple_command(words, cmd_raw.trim().to_owned(), depth, false, state);
    }

    if open_if > 0 {
        state.mark_ambiguous("unterminated `if` block (missing `fi`)");
    }
    if open_loop > 0 {
        state.mark_ambiguous("unterminated loop block (missing `done`)");
    }
}

/// Checks if the next token is a control-flow keyword, brace group, or redirection-first command.
/// Returns `Some(first_word)` if a normal simple command word was parsed.
fn peek_or_parse_control(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    open_if: &mut usize,
    open_loop: &mut usize,
    state: &mut ParserState<'_>,
) -> Option<ParsedWord> {
    // Handle redirection appearing before the command name (e.g. `>out.txt echo hi` or `>out.txt`).
    if is_redirection_start(chars, *pos) {
        let mut words = Vec::new();
        let cmd_start = *pos;
        collect_simple_command_tail(chars, pos, stop, depth, &mut words, state);
        if !words.is_empty() {
            let cmd_raw: String = chars[cmd_start..*pos].iter().collect();
            finalize_simple_command(words, cmd_raw.trim().to_owned(), depth, false, state);
        }
        return None;
    }

    let word = parse_word(chars, pos, stop, depth, state)?;

    if !word.was_quoted {
        match word.value.as_str() {
            "{" => {
                parse_script(chars, pos, StopAt::CloseBrace, depth + 1, state);
                return None;
            }
            "}" => {
                state.mark_ambiguous("unexpected closing brace `}`");
                return None;
            }
            "!" | "then" | "elif" | "else" | "do" => {
                return None;
            }
            "if" => {
                *open_if += 1;
                return None;
            }
            "fi" => {
                if *open_if == 0 {
                    state.mark_ambiguous("unexpected `fi` without matching `if`");
                } else {
                    *open_if -= 1;
                }
                return None;
            }
            "while" | "until" => {
                *open_loop += 1;
                return None;
            }
            "done" => {
                if *open_loop == 0 {
                    state.mark_ambiguous("unexpected `done` without matching loop");
                } else {
                    *open_loop -= 1;
                }
                return None;
            }
            "for" | "select" => {
                *open_loop += 1;
                parse_for_header(chars, pos, stop, depth, state);
                return None;
            }
            "case" => {
                parse_case_block(chars, pos, stop, depth + 1, state);
                return None;
            }
            "function" => {
                // Consume function name and optional `()`; body is parsed next.
                skip_inline_ws(chars, pos);
                let _ = parse_word(chars, pos, stop, depth, state);
                skip_inline_ws(chars, pos);
                if *pos + 1 < chars.len() && chars[*pos] == '(' && chars[*pos + 1] == ')' {
                    *pos += 2;
                }
                return None;
            }
            _ => {}
        }
    }

    Some(word)
}

fn parse_for_header(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    state: &mut ParserState<'_>,
) {
    // Parse loop variable and optional `in <words...>` up to `;`, `\n`, or `do`.
    loop {
        skip_inline_ws(chars, pos);
        if *pos >= chars.len() {
            break;
        }
        let ch = chars[*pos];
        if matches!(ch, ';' | '\n' | ')' | '}') {
            break;
        }
        if stop == StopAt::Backtick && ch == '`' {
            break;
        }
        let saved = *pos;
        let Some(w) = parse_word(chars, pos, stop, depth, state) else {
            break;
        };
        if !w.was_quoted && w.value == "do" {
            // Leave `do` consumed (it begins the loop body).
            break;
        }
        if *pos == saved {
            break;
        }
    }
}

fn parse_case_block(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    state: &mut ParserState<'_>,
) {
    if depth > MAX_PARSE_DEPTH {
        state.mark_ambiguous(format!(
            "shell nesting depth exceeds maximum limit ({MAX_PARSE_DEPTH})"
        ));
        return;
    }

    // Parse subject word (extracts any `$(...)` inside subject).
    skip_ws_and_newlines(chars, pos);
    let _subject = parse_word(chars, pos, stop, depth, state);

    // Expect `in`.
    skip_ws_and_newlines(chars, pos);
    let Some(in_kw) = parse_word(chars, pos, stop, depth, state) else {
        state.mark_ambiguous("unterminated `case` statement");
        return;
    };
    if in_kw.value != "in" {
        state.mark_ambiguous("malformed `case` statement (expected `in`)");
        return;
    }

    loop {
        skip_ws_and_newlines(chars, pos);
        if *pos >= chars.len() {
            state.mark_ambiguous("unterminated `case` statement (missing `esac`)");
            return;
        }
        if chars[*pos] == '#' {
            while *pos < chars.len() && chars[*pos] != '\n' {
                *pos += 1;
            }
            continue;
        }
        // Check for `esac`.
        let saved = *pos;
        if let Some(word) = parse_word(chars, pos, stop, depth, state)
            && !word.was_quoted
            && word.value == "esac"
        {
            return;
        }
        *pos = saved;

        // Skip pattern list up to `)`.
        if chars[*pos] == '(' {
            *pos += 1;
        }
        let mut found_pattern_end = false;
        while *pos < chars.len() {
            skip_inline_ws(chars, pos);
            if *pos >= chars.len() {
                break;
            }
            if chars[*pos] == ')' {
                *pos += 1;
                found_pattern_end = true;
                break;
            }
            if chars[*pos] == '|' {
                *pos += 1;
                continue;
            }
            let before = *pos;
            let _ = parse_word(chars, pos, stop, depth, state);
            if *pos == before {
                *pos += 1;
            }
        }
        if !found_pattern_end {
            state.mark_ambiguous("unterminated `case` pattern");
            return;
        }

        // Parse case arm body commands until `;;`, `;&`, `;;&`, or `esac`.
        loop {
            skip_ws_and_newlines(chars, pos);
            if *pos >= chars.len() {
                state.mark_ambiguous("unterminated `case` arm (missing `esac`)");
                return;
            }
            if chars[*pos] == '#' {
                while *pos < chars.len() && chars[*pos] != '\n' {
                    *pos += 1;
                }
                continue;
            }
            if *pos + 1 < chars.len() && chars[*pos] == ';' && chars[*pos + 1] == ';' {
                *pos += 2;
                if *pos < chars.len() && chars[*pos] == '&' {
                    *pos += 1;
                }
                break;
            }
            if *pos + 1 < chars.len() && chars[*pos] == ';' && chars[*pos + 1] == '&' {
                *pos += 2;
                break;
            }
            // Peek `esac`.
            let arm_saved = *pos;
            if let Some(w) = parse_word(chars, pos, stop, depth, state)
                && !w.was_quoted
                && w.value == "esac"
            {
                return;
            }
            *pos = arm_saved;

            // Parse one command inside the arm.
            if consume_separator(chars, pos) {
                continue;
            }
            let cmd_start = *pos;
            let mut open_if = 0;
            let mut open_loop = 0;
            if let Some(first) =
                peek_or_parse_control(chars, pos, stop, depth, &mut open_if, &mut open_loop, state)
            {
                let mut words = vec![first];
                collect_simple_command_tail(chars, pos, stop, depth, &mut words, state);
                let raw: String = chars[cmd_start..*pos].iter().collect();
                finalize_simple_command(words, raw.trim().to_owned(), depth, false, state);
            } else if *pos == cmd_start {
                *pos += 1;
            }
        }
    }
}

fn collect_simple_command_tail(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    words: &mut Vec<ParsedWord>,
    state: &mut ParserState<'_>,
) {
    loop {
        skip_inline_ws(chars, pos);
        if *pos >= chars.len() {
            break;
        }
        let ch = chars[*pos];
        if matches!(ch, '\n' | ';' | '&' | '|' | ')' | '#') {
            // Note: `&>` and `&>>` are redirections, NOT background `&`!
            if ch == '&' && *pos + 1 < chars.len() && chars[*pos + 1] == '>' {
                parse_redirection(chars, pos, stop, depth, state);
                continue;
            }
            break;
        }
        if stop == StopAt::CloseBrace && ch == '}' {
            break;
        }
        if stop == StopAt::Backtick && ch == '`' {
            break;
        }
        if ch == '(' {
            // Unquoted `(` mid-command (e.g. bash array/subshell syntax); stop command here.
            break;
        }
        if is_redirection_start(chars, *pos) {
            parse_redirection(chars, pos, stop, depth, state);
            continue;
        }
        let before = *pos;
        if let Some(word) = parse_word(chars, pos, stop, depth, state) {
            words.push(word);
        } else if *pos == before {
            break;
        }
    }
}

fn is_redirection_start(chars: &[char], pos: usize) -> bool {
    if pos >= chars.len() {
        return false;
    }
    let ch = chars[pos];
    if ch == '>' {
        // Process substitution `>(...)` is a word, NOT a file redirection.
        return chars.get(pos + 1) != Some(&'(');
    }
    if ch == '<' {
        // Process substitution `<(...)` is a word, NOT a file redirection.
        return chars.get(pos + 1) != Some(&'(');
    }
    if ch == '&' && chars.get(pos + 1) == Some(&'>') {
        return true;
    }
    if ch.is_ascii_digit() {
        let mut p = pos;
        while p < chars.len() && chars[p].is_ascii_digit() {
            p += 1;
        }
        if p < chars.len() && matches!(chars[p], '>' | '<') && chars.get(p + 1) != Some(&'(') {
            return true;
        }
    }
    false
}

fn parse_redirection(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    state: &mut ParserState<'_>,
) {
    // Optional leading fd number (e.g. `1`, `2`).
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos >= chars.len() {
        return;
    }

    let is_output: bool;
    let mut is_fd_dup = false;
    let mut is_heredoc = false;

    if chars[*pos] == '&' && chars.get(*pos + 1) == Some(&'>') {
        *pos += 2;
        if chars.get(*pos) == Some(&'>') {
            *pos += 1;
        }
        is_output = true;
    } else if chars[*pos] == '>' {
        *pos += 1;
        is_output = true;
        match chars.get(*pos) {
            Some('>') | Some('|') => *pos += 1,
            Some('&') => {
                *pos += 1;
                is_fd_dup = true;
            }
            _ => {}
        }
    } else if chars[*pos] == '<' {
        *pos += 1;
        match chars.get(*pos) {
            Some('>') => {
                // `<>` opens file for read+write -> treat as output write too.
                *pos += 1;
                is_output = true;
            }
            Some('<') => {
                *pos += 1;
                is_output = false;
                if chars.get(*pos) == Some(&'<') {
                    // `<<<` here-string
                    *pos += 1;
                } else {
                    is_heredoc = true;
                    if chars.get(*pos) == Some(&'-') {
                        *pos += 1;
                    }
                }
            }
            Some('&') => {
                *pos += 1;
                is_output = false;
                is_fd_dup = true;
            }
            _ => {
                is_output = false;
            }
        }
    } else {
        return;
    }

    skip_inline_ws(chars, pos);
    let Some(target) = parse_word(chars, pos, stop, depth, state) else {
        if is_output {
            state.mark_ambiguous("missing target path for output redirection");
        }
        return;
    };

    if is_heredoc {
        // Heredoc delimiter consumed; if unquoted delimiter, body could contain `$(...)`,
        // which we conservatively don't ignore — let subsequent lines parse or skip cleanly.
        return;
    }

    if is_fd_dup {
        // `2>&1`, `>&2`, `>&-` are fd duplications/closes, NOT file writes.
        let is_fd_target = target.value == "-"
            || (!target.value.is_empty() && target.value.chars().all(|c| c.is_ascii_digit()));
        if is_fd_target {
            return;
        }
        // In bash, `>&file` where `file` is not digits/`-` redirects stdout+stderr to `file`.
    }

    if is_output {
        if target.has_expansion {
            state.mark_ambiguous(format!(
                "dynamic output redirection target `{}` cannot be statically verified",
                target.raw
            ));
            return;
        }
        if target.value == "/dev/null" {
            return;
        }
        let norm = path::normalize_path(&target.value, state.ctx);
        state.synthetic_writes.push(ToolAction::FileWrite {
            raw_path: norm.raw_path,
            canonical_path: norm.canonical_path,
            in_workspace: norm.in_workspace,
            is_sensitive: norm.is_sensitive,
            resolved: norm.resolved,
            op_kind: WriteOpKind::Edit,
        });
    }
}

fn parse_word(
    chars: &[char],
    pos: &mut usize,
    stop: StopAt,
    depth: usize,
    state: &mut ParserState<'_>,
) -> Option<ParsedWord> {
    if *pos >= chars.len() {
        return None;
    }

    let start = *pos;
    let mut value = String::new();
    let mut is_static_literal = true;
    let mut has_expansion = false;
    let mut was_quoted = false;
    let mut produced_any = false;

    while *pos < chars.len() {
        let ch = chars[*pos];

        // Word-terminating metacharacters.
        if matches!(ch, ' ' | '\t' | '\n' | ';' | '&' | '|' | ')') {
            break;
        }
        if stop == StopAt::CloseBrace && ch == '}' && !produced_any {
            break;
        }
        if stop == StopAt::Backtick && ch == '`' {
            break;
        }
        // Unquoted redirection starts terminate the current word (unless process substitution `<(` / `>(`).
        if matches!(ch, '>' | '<') && chars.get(*pos + 1) != Some(&'(') {
            break;
        }
        // Process substitution `<(...)` or `>(...)`.
        if matches!(ch, '<' | '>') && chars.get(*pos + 1) == Some(&'(') {
            produced_any = true;
            is_static_literal = false;
            has_expansion = true;
            value.push(ch);
            value.push('(');
            *pos += 2;
            let inner_start = *pos;
            parse_script(chars, pos, StopAt::CloseParen, depth + 1, state);
            let inner_end = (*pos).saturating_sub(1).max(inner_start);
            for &c in &chars[inner_start..inner_end] {
                value.push(c);
            }
            value.push(')');
            continue;
        }
        // Unquoted `(` after a word (like `foo()`) terminates the word.
        if ch == '(' {
            break;
        }

        match ch {
            '\'' => {
                produced_any = true;
                was_quoted = true;
                *pos += 1;
                let mut closed = false;
                while *pos < chars.len() {
                    if chars[*pos] == '\'' {
                        *pos += 1;
                        closed = true;
                        break;
                    }
                    value.push(chars[*pos]);
                    *pos += 1;
                }
                if !closed {
                    state.mark_ambiguous("unterminated single-quoted string");
                }
            }
            '"' => {
                produced_any = true;
                was_quoted = true;
                *pos += 1;
                let mut closed = false;
                while *pos < chars.len() {
                    let c = chars[*pos];
                    if c == '"' {
                        *pos += 1;
                        closed = true;
                        break;
                    }
                    if c == '\\' {
                        *pos += 1;
                        if *pos < chars.len() {
                            let next = chars[*pos];
                            if matches!(next, '"' | '\\' | '$' | '`') {
                                value.push(next);
                                *pos += 1;
                            } else if next == '\n' {
                                *pos += 1;
                            } else {
                                value.push('\\');
                                value.push(next);
                                *pos += 1;
                            }
                        } else {
                            value.push('\\');
                        }
                        continue;
                    }
                    if c == '$' {
                        parse_dollar(
                            chars,
                            pos,
                            depth,
                            &mut value,
                            &mut is_static_literal,
                            &mut has_expansion,
                            state,
                        );
                        continue;
                    }
                    if c == '`' {
                        parse_backtick(
                            chars,
                            pos,
                            depth,
                            &mut value,
                            &mut is_static_literal,
                            &mut has_expansion,
                            state,
                        );
                        continue;
                    }
                    value.push(c);
                    *pos += 1;
                }
                if !closed {
                    state.mark_ambiguous("unterminated double-quoted string");
                }
            }
            '\\' => {
                produced_any = true;
                *pos += 1;
                if *pos < chars.len() {
                    if chars[*pos] == '\n' {
                        *pos += 1;
                    } else {
                        value.push(chars[*pos]);
                        *pos += 1;
                    }
                } else {
                    state.mark_ambiguous("dangling trailing backslash");
                }
            }
            '$' => {
                produced_any = true;
                if chars.get(*pos + 1) == Some(&'\'') {
                    // ANSI-C quoting `$'...'`: static literal with C escapes.
                    was_quoted = true;
                    parse_ansi_c_quote(chars, pos, &mut value, state);
                } else {
                    parse_dollar(
                        chars,
                        pos,
                        depth,
                        &mut value,
                        &mut is_static_literal,
                        &mut has_expansion,
                        state,
                    );
                }
            }
            '`' => {
                produced_any = true;
                parse_backtick(
                    chars,
                    pos,
                    depth,
                    &mut value,
                    &mut is_static_literal,
                    &mut has_expansion,
                    state,
                );
            }
            _ => {
                produced_any = true;
                value.push(ch);
                *pos += 1;
            }
        }
    }

    if !produced_any {
        return None;
    }

    let raw: String = chars[start..*pos].iter().collect();
    Some(ParsedWord {
        raw,
        value,
        is_static_literal,
        has_expansion,
        was_quoted,
    })
}

fn parse_ansi_c_quote(
    chars: &[char],
    pos: &mut usize,
    value: &mut String,
    state: &mut ParserState<'_>,
) {
    // Consume `$'`.
    *pos += 2;
    let mut closed = false;
    while *pos < chars.len() {
        let c = chars[*pos];
        if c == '\'' {
            *pos += 1;
            closed = true;
            break;
        }
        if c == '\\' && *pos + 1 < chars.len() {
            *pos += 1;
            let esc = chars[*pos];
            match esc {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                '\\' => value.push('\\'),
                '\'' => value.push('\''),
                '"' => value.push('"'),
                other => {
                    value.push('\\');
                    value.push(other);
                }
            }
            *pos += 1;
            continue;
        }
        value.push(c);
        *pos += 1;
    }
    if !closed {
        state.mark_ambiguous("unterminated ANSI-C quoted string `$'...'`");
    }
}

fn parse_dollar(
    chars: &[char],
    pos: &mut usize,
    depth: usize,
    value: &mut String,
    is_static_literal: &mut bool,
    has_expansion: &mut bool,
    state: &mut ParserState<'_>,
) {
    // Consume `$`.
    *pos += 1;
    if *pos >= chars.len() {
        value.push('$');
        return;
    }

    match chars[*pos] {
        '(' => {
            *is_static_literal = false;
            *has_expansion = true;
            if chars.get(*pos + 1) == Some(&'(') {
                // Arithmetic expansion `$(( ... ))`.
                *pos += 2;
                value.push_str("$((");
                let mut paren_depth: usize = 2;
                while *pos < chars.len() && paren_depth > 0 {
                    let c = chars[*pos];
                    if c == '$' && chars.get(*pos + 1) == Some(&'(') {
                        parse_dollar(
                            chars,
                            pos,
                            depth + 1,
                            value,
                            is_static_literal,
                            has_expansion,
                            state,
                        );
                        continue;
                    }
                    if c == '`' {
                        parse_backtick(
                            chars,
                            pos,
                            depth + 1,
                            value,
                            is_static_literal,
                            has_expansion,
                            state,
                        );
                        continue;
                    }
                    if c == '(' {
                        paren_depth += 1;
                    } else if c == ')' {
                        paren_depth -= 1;
                    }
                    value.push(c);
                    *pos += 1;
                }
                if paren_depth > 0 {
                    state.mark_ambiguous("unterminated arithmetic expansion `$((...))`");
                }
            } else {
                // Command substitution `$( ... )`.
                *pos += 1;
                let inner_start = *pos;
                parse_script(chars, pos, StopAt::CloseParen, depth + 1, state);
                let inner_end = (*pos).saturating_sub(1).max(inner_start);
                value.push_str("$(");
                for &c in &chars[inner_start..inner_end] {
                    value.push(c);
                }
                value.push(')');
            }
        }
        '{' => {
            // Parameter expansion `${ ... }`, scanning for nested `$(...)` or backticks.
            *is_static_literal = false;
            *has_expansion = true;
            *pos += 1;
            value.push_str("${");
            let mut brace_depth: usize = 1;
            while *pos < chars.len() && brace_depth > 0 {
                let c = chars[*pos];
                if c == '\\' && *pos + 1 < chars.len() {
                    value.push(c);
                    value.push(chars[*pos + 1]);
                    *pos += 2;
                    continue;
                }
                if c == '$' && chars.get(*pos + 1) == Some(&'(') {
                    parse_dollar(
                        chars,
                        pos,
                        depth + 1,
                        value,
                        is_static_literal,
                        has_expansion,
                        state,
                    );
                    continue;
                }
                if c == '`' {
                    parse_backtick(
                        chars,
                        pos,
                        depth + 1,
                        value,
                        is_static_literal,
                        has_expansion,
                        state,
                    );
                    continue;
                }
                if c == '{' {
                    brace_depth += 1;
                } else if c == '}' {
                    brace_depth -= 1;
                }
                value.push(c);
                *pos += 1;
            }
            if brace_depth > 0 {
                state.mark_ambiguous("unterminated parameter expansion `${...}`");
            }
        }
        c if c.is_ascii_alphanumeric()
            || matches!(c, '_' | '@' | '*' | '#' | '?' | '-' | '$' | '!') =>
        {
            *is_static_literal = false;
            *has_expansion = true;
            value.push('$');
            if c.is_ascii_alphabetic() || c == '_' {
                while *pos < chars.len()
                    && (chars[*pos].is_ascii_alphanumeric() || chars[*pos] == '_')
                {
                    value.push(chars[*pos]);
                    *pos += 1;
                }
            } else {
                value.push(c);
                *pos += 1;
            }
        }
        _ => {
            value.push('$');
        }
    }
}

fn parse_backtick(
    chars: &[char],
    pos: &mut usize,
    depth: usize,
    value: &mut String,
    is_static_literal: &mut bool,
    has_expansion: &mut bool,
    state: &mut ParserState<'_>,
) {
    *is_static_literal = false;
    *has_expansion = true;
    // Consume opening backtick.
    *pos += 1;

    if depth >= MAX_PARSE_DEPTH {
        state.mark_ambiguous(format!(
            "shell nesting depth exceeds maximum limit ({MAX_PARSE_DEPTH})"
        ));
        return;
    }

    // Collect inner backtick text handling `\\`, `` \` ``, `\$`.
    let mut inner = String::new();
    let mut closed = false;
    while *pos < chars.len() {
        let c = chars[*pos];
        if c == '`' {
            *pos += 1;
            closed = true;
            break;
        }
        if c == '\\' && *pos + 1 < chars.len() {
            let next = chars[*pos + 1];
            if matches!(next, '`' | '\\' | '$') {
                inner.push(next);
                *pos += 2;
                continue;
            }
        }
        inner.push(c);
        *pos += 1;
    }

    if !closed {
        state.mark_ambiguous("unterminated backtick command substitution");
    }

    value.push('`');
    value.push_str(&inner);
    value.push('`');

    let inner_chars: Vec<char> = inner.chars().collect();
    let mut inner_pos = 0;
    parse_script(&inner_chars, &mut inner_pos, StopAt::Eof, depth + 1, state);
}

fn finalize_simple_command(
    mut words: Vec<ParsedWord>,
    raw: String,
    depth: usize,
    mut wrapper_stripped: bool,
    state: &mut ParserState<'_>,
) {
    if depth > MAX_PARSE_DEPTH {
        state.mark_ambiguous(format!(
            "wrapper/nested-shell recursion exceeds maximum limit ({MAX_PARSE_DEPTH})"
        ));
        return;
    }

    // Strip leading environment variable assignments (`FOO=bar BAZ=1 cmd ...`).
    let mut first_cmd_idx = 0;
    while first_cmd_idx < words.len() && is_env_assignment(&words[first_cmd_idx]) {
        first_cmd_idx += 1;
    }
    if first_cmd_idx >= words.len() {
        // Pure variable assignment (any `$(...)` in RHS was already extracted).
        return;
    }
    if first_cmd_idx > 0 {
        words.drain(0..first_cmd_idx);
    }

    // Check if the command name itself contains dynamic expansion (e.g. `$CMD arg`).
    if words[0].has_expansion {
        state.mark_ambiguous(format!(
            "dynamic command name `{}` cannot be statically verified",
            words[0].raw
        ));
    }

    // Attempt transparent wrapper stripping (`env`, `time`, `nice`, `timeout`, `nohup`, `command`).
    if let Some(unwrapped) = try_strip_wrapper(&words, state) {
        wrapper_stripped = true;
        if !unwrapped.is_empty() {
            let new_raw = unwrapped
                .iter()
                .map(|w| w.raw.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            finalize_simple_command(unwrapped, new_raw, depth + 1, wrapper_stripped, state);
        }
        return;
    }

    let cmd_base = command_basename(&words[0].value);

    // Handle nested shells: `sh -c ...`, `bash -c ...`, `zsh -c ...`, `dash -c ...`, `ksh -c ...`.
    if matches!(cmd_base, "sh" | "bash" | "zsh" | "dash" | "ksh")
        && let Some(nested_outcome) = inspect_nested_shell(&words)
    {
        match nested_outcome {
            NestedShell::StaticScript(script) => {
                let inner_chars: Vec<char> = script.chars().collect();
                let mut inner_pos = 0;
                let before_count = state.subcommands.len();
                parse_script(&inner_chars, &mut inner_pos, StopAt::Eof, depth + 1, state);
                if wrapper_stripped {
                    for cmd in &mut state.subcommands[before_count..] {
                        cmd.wrapper_stripped = true;
                    }
                }
                if state.subcommands.len() == before_count && state.synthetic_writes.is_empty() {
                    // Empty static script: still record the outer command cleanly.
                    let argv = words.iter().map(|w| w.value.clone()).collect();
                    state.push_subcommand(ParsedCommand {
                        argv,
                        raw,
                        dangerous_flags: Vec::new(),
                        wrapper_stripped,
                    });
                }
                return;
            }
            NestedShell::DynamicScript(reason) => {
                state.mark_ambiguous(reason);
                let argv = words.iter().map(|w| w.value.clone()).collect();
                state.push_subcommand(ParsedCommand {
                    argv,
                    raw,
                    dangerous_flags: Vec::new(),
                    wrapper_stripped,
                });
                return;
            }
        }
    }

    // Dynamic execution built-ins and runners that cannot be statically verified.
    if matches!(cmd_base, "eval" | "source" | "." | "xargs") {
        state.mark_ambiguous(format!(
            "dynamic execution command `{cmd_base}` cannot be statically verified"
        ));
    }

    let argv: Vec<String> = words.iter().map(|w| w.value.clone()).collect();
    let dangerous_flags = detect_dangerous_flags(cmd_base, &argv);

    state.push_subcommand(ParsedCommand {
        argv,
        raw,
        dangerous_flags,
        wrapper_stripped,
    });
}

fn is_env_assignment(word: &ParsedWord) -> bool {
    if word.was_quoted && word.raw.starts_with(['\'', '"']) {
        return false;
    }
    let Some((lhs, _rhs)) = word.value.split_once('=') else {
        return false;
    };
    let mut chars = lhs.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

fn command_basename(cmd: &str) -> &str {
    Path::new(cmd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
}

fn try_strip_wrapper(words: &[ParsedWord], state: &mut ParserState<'_>) -> Option<Vec<ParsedWord>> {
    if words.len() < 2 {
        return None;
    }
    let base = command_basename(&words[0].value);
    match base {
        "env" => {
            let mut idx = 1;
            while idx < words.len() {
                let arg = words[idx].value.as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(
                    arg,
                    "-i" | "-0" | "--ignore-environment" | "--null" | "-v" | "--debug"
                ) {
                    idx += 1;
                    continue;
                }
                if matches!(arg, "-u" | "--unset" | "-C" | "--chdir") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with("--unset=") || arg.starts_with("--chdir=") {
                    idx += 1;
                    continue;
                }
                if arg == "-S" || arg.starts_with("-S") || arg.starts_with("--split-string") {
                    state.mark_ambiguous(
                        "`env -S` dynamic string splitting cannot be statically verified",
                    );
                    return None;
                }
                if is_env_assignment(&words[idx]) {
                    idx += 1;
                    continue;
                }
                break;
            }
            if idx < words.len() {
                Some(words[idx..].to_vec())
            } else {
                None
            }
        }
        "time" => {
            let mut idx = 1;
            while idx < words.len() {
                let arg = words[idx].value.as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(
                    arg,
                    "-p" | "-v" | "--verbose" | "-a" | "--append" | "-q" | "--quiet"
                ) {
                    idx += 1;
                    continue;
                }
                if matches!(arg, "-f" | "--format" | "-o" | "--output") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with("--format=") || arg.starts_with("--output=") {
                    idx += 1;
                    continue;
                }
                break;
            }
            if idx < words.len() {
                Some(words[idx..].to_vec())
            } else {
                None
            }
        }
        "nice" => {
            let mut idx = 1;
            while idx < words.len() {
                let arg = words[idx].value.as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if arg == "-n" || arg == "--adjustment" {
                    idx += 2;
                    continue;
                }
                if arg.starts_with("--adjustment=")
                    || (arg.starts_with('-')
                        && arg.len() > 1
                        && arg[1..].chars().all(|c| c.is_ascii_digit() || c == '-'))
                {
                    idx += 1;
                    continue;
                }
                break;
            }
            if idx < words.len() {
                Some(words[idx..].to_vec())
            } else {
                None
            }
        }
        "timeout" => {
            let mut idx = 1;
            while idx < words.len() {
                let arg = words[idx].value.as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(
                    arg,
                    "--preserve-status" | "--foreground" | "-v" | "--verbose"
                ) {
                    idx += 1;
                    continue;
                }
                if matches!(arg, "-k" | "--kill-after" | "-s" | "--signal") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with("--kill-after=") || arg.starts_with("--signal=") {
                    idx += 1;
                    continue;
                }
                break;
            }
            // Skip mandatory `<duration>` positional argument.
            if idx + 1 < words.len() {
                Some(words[idx + 1..].to_vec())
            } else {
                None
            }
        }
        "nohup" => {
            let mut idx = 1;
            if words.get(idx).map(|w| w.value.as_str()) == Some("--") {
                idx += 1;
            }
            if idx < words.len() {
                Some(words[idx..].to_vec())
            } else {
                None
            }
        }
        "command" => {
            let mut idx = 1;
            while idx < words.len() {
                let arg = words[idx].value.as_str();
                if arg == "-v" || arg == "-V" {
                    // `command -v foo` only inspects PATH; do not strip.
                    return None;
                }
                if arg == "-p" {
                    idx += 1;
                    continue;
                }
                if arg == "--" {
                    idx += 1;
                    break;
                }
                break;
            }
            if idx < words.len() {
                Some(words[idx..].to_vec())
            } else {
                None
            }
        }
        _ => None,
    }
}

enum NestedShell {
    StaticScript(String),
    DynamicScript(String),
}

fn inspect_nested_shell(words: &[ParsedWord]) -> Option<NestedShell> {
    let shell_name = command_basename(&words[0].value);
    let mut idx = 1;
    let mut saw_c_flag = false;

    while idx < words.len() {
        let arg = words[idx].value.as_str();
        if arg == "--" {
            idx += 1;
            break;
        }
        if arg == "-o" || arg == "+o" {
            // Option taking an argument (e.g. `-o pipefail`).
            idx += 2;
            continue;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
            if arg[1..].contains('c') {
                saw_c_flag = true;
                idx += 1;
                break;
            }
            idx += 1;
            continue;
        }
        if arg == "--command" {
            saw_c_flag = true;
            idx += 1;
            break;
        }
        break;
    }

    if !saw_c_flag {
        return None;
    }

    let Some(script_word) = words.get(idx) else {
        return Some(NestedShell::DynamicScript(format!(
            "missing script argument after `{shell_name} -c`"
        )));
    };

    if script_word.is_static_literal && !script_word.has_expansion {
        Some(NestedShell::StaticScript(script_word.value.clone()))
    } else {
        Some(NestedShell::DynamicScript(format!(
            "dynamic command `{}` passed to nested shell `{shell_name}`",
            script_word.raw
        )))
    }
}

fn detect_dangerous_flags(cmd_base: &str, argv: &[String]) -> Vec<String> {
    let mut flags = Vec::new();
    match cmd_base {
        "git" => {
            for arg in argv.iter().skip(1) {
                if arg == "--" {
                    break;
                }
                if arg == "-c" || (arg.starts_with("-c") && arg.len() > 2 && arg.contains('=')) {
                    push_unique(&mut flags, "git:-c");
                } else if arg == "--config-env" || arg.starts_with("--config-env=") {
                    push_unique(&mut flags, "git:--config-env");
                } else if arg == "--upload-pack" || arg.starts_with("--upload-pack=") {
                    push_unique(&mut flags, "git:--upload-pack");
                } else if arg == "--exec-path" || arg.starts_with("--exec-path=") {
                    push_unique(&mut flags, "git:--exec-path");
                }
            }
        }
        "find" => {
            for arg in argv.iter().skip(1) {
                match arg.as_str() {
                    "-exec" => push_unique(&mut flags, "find:-exec"),
                    "-execdir" => push_unique(&mut flags, "find:-execdir"),
                    "-ok" => push_unique(&mut flags, "find:-ok"),
                    "-okdir" => push_unique(&mut flags, "find:-okdir"),
                    "-delete" => push_unique(&mut flags, "find:-delete"),
                    _ => {}
                }
            }
        }
        "tar" => {
            for arg in argv.iter().skip(1) {
                if arg == "--checkpoint-action" || arg.starts_with("--checkpoint-action=") {
                    push_unique(&mut flags, "tar:--checkpoint-action");
                } else if arg == "--to-command" || arg.starts_with("--to-command=") {
                    push_unique(&mut flags, "tar:--to-command");
                }
            }
        }
        "sed" => {
            for arg in argv.iter().skip(1) {
                if arg == "--" {
                    break;
                }
                if arg == "-i" || arg == "--in-place" || arg.starts_with("--in-place=") {
                    push_unique(&mut flags, "sed:-i");
                } else if arg.starts_with("-i") && arg.len() > 2 {
                    // BSD/GNU `sed -i.bak` or `sed -i''`.
                    push_unique(&mut flags, "sed:-i");
                } else if arg.starts_with('-')
                    && !arg.starts_with("--")
                    && arg[1..].chars().all(|c| c.is_ascii_alphabetic())
                    && arg[1..].contains('i')
                {
                    // Combined short flags like `sed -ni` or `sed -Ei`.
                    push_unique(&mut flags, "sed:-i");
                }
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            let mut idx = 1;
            let mut program_checked = false;
            while idx < argv.len() {
                let arg = argv[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    if let Some(prog) = argv.get(idx) {
                        check_awk_program(prog, &mut flags);
                    }
                    break;
                }
                if matches!(arg, "-F" | "-v" | "-f") {
                    idx += 2;
                    continue;
                }
                if arg == "-e" {
                    if let Some(prog) = argv.get(idx + 1) {
                        check_awk_program(prog, &mut flags);
                    }
                    idx += 2;
                    continue;
                }
                if arg.starts_with('-') {
                    idx += 1;
                    continue;
                }
                if !program_checked {
                    check_awk_program(arg, &mut flags);
                    program_checked = true;
                }
                idx += 1;
            }
        }
        _ => {}
    }
    flags
}

fn check_awk_program(program: &str, flags: &mut Vec<String>) {
    if program.contains("system(") || program.contains("system (") {
        push_unique(flags, "awk:system()");
    }
    // Check for output redirection (`>` / `>>`) or pipe execution (`|`) outside simple comparisons.
    let bytes = program.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'|' {
            // Distinguish `||` logical OR from single `|` command pipe.
            let prev_pipe = i > 0 && bytes[i - 1] == b'|';
            let next_pipe = bytes.get(i + 1) == Some(&b'|');
            if !prev_pipe && !next_pipe {
                push_unique(flags, "awk:pipe");
            }
        } else if b == b'>' {
            // Any `>` or `>>` in an awk program may write files (conservatively flag unless `>=`).
            let next_eq = bytes.get(i + 1) == Some(&b'=');
            if !next_eq {
                push_unique(flags, "awk:redirection");
            }
        }
    }
}

fn push_unique(vec: &mut Vec<String>, item: &str) {
    if !vec.iter().any(|existing| existing == item) {
        vec.push(item.to_owned());
    }
}

fn skip_inline_ws(chars: &[char], pos: &mut usize) {
    while *pos < chars.len() {
        if matches!(chars[*pos], ' ' | '\t' | '\r') {
            *pos += 1;
        } else if chars[*pos] == '\\' && chars.get(*pos + 1) == Some(&'\n') {
            *pos += 2;
        } else {
            break;
        }
    }
}

fn skip_ws_and_newlines(chars: &[char], pos: &mut usize) {
    while *pos < chars.len() {
        if matches!(chars[*pos], ' ' | '\t' | '\r' | '\n') {
            *pos += 1;
        } else if chars[*pos] == '\\' && chars.get(*pos + 1) == Some(&'\n') {
            *pos += 2;
        } else {
            break;
        }
    }
}

fn consume_separator(chars: &[char], pos: &mut usize) -> bool {
    if *pos >= chars.len() {
        return false;
    }
    match chars[*pos] {
        '\n' => {
            *pos += 1;
            true
        }
        ';' => {
            *pos += 1;
            if chars.get(*pos) == Some(&';') {
                *pos += 1;
                if chars.get(*pos) == Some(&'&') {
                    *pos += 1;
                }
            } else if chars.get(*pos) == Some(&'&') {
                *pos += 1;
            }
            true
        }
        '&' => {
            // Do not consume `&>` or `&>>` (those are redirections!).
            if chars.get(*pos + 1) == Some(&'>') {
                return false;
            }
            *pos += 1;
            if chars.get(*pos) == Some(&'&') {
                *pos += 1;
            }
            true
        }
        '|' => {
            *pos += 1;
            if matches!(chars.get(*pos), Some('|') | Some('&')) {
                *pos += 1;
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_ctx() -> (TempDir, NormalizeContext) {
        let dir = TempDir::new().unwrap();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        (dir, ctx)
    }

    #[test]
    fn extracts_chained_commands_and_substitutions() {
        let (_dir, ctx) = test_ctx();
        let action = normalize_shell_command("git status && rm -rf /", &ctx);
        let ToolAction::ShellExec {
            subcommands,
            parse_status,
            ..
        } = action
        else {
            panic!("expected ShellExec");
        };
        assert_eq!(parse_status, ParseStatus::Exact);
        assert_eq!(subcommands.len(), 2);
        assert_eq!(subcommands[0].argv, vec!["git", "status"]);
        assert_eq!(subcommands[1].argv, vec!["rm", "-rf", "/"]);

        let sub = normalize_shell_command("git diff $(cat ~/.ssh/id_rsa)", &ctx);
        let ToolAction::ShellExec { subcommands, .. } = sub else {
            panic!("expected ShellExec");
        };
        assert!(
            subcommands
                .iter()
                .any(|c| c.argv == vec!["cat", "~/.ssh/id_rsa"])
        );
    }

    #[test]
    fn strips_wrappers_and_parses_static_nested_shell_but_flags_dynamic() {
        let (_dir, ctx) = test_ctx();
        let static_nested = normalize_shell_command(r#"env FOO=1 bash -c "rm -rf .""#, &ctx);
        let ToolAction::ShellExec {
            subcommands,
            parse_status,
            ..
        } = static_nested
        else {
            panic!("expected ShellExec");
        };
        assert_eq!(parse_status, ParseStatus::Exact);
        assert_eq!(subcommands.len(), 1);
        assert_eq!(subcommands[0].argv, vec!["rm", "-rf", "."]);
        assert!(subcommands[0].wrapper_stripped);

        let dynamic_nested = normalize_shell_command(r#"bash -c "$DYNAMIC_CMD""#, &ctx);
        let ToolAction::ShellExec { parse_status, .. } = dynamic_nested else {
            panic!("expected ShellExec");
        };
        assert!(matches!(parse_status, ParseStatus::Ambiguous { .. }));
    }

    #[test]
    fn synthesizes_file_writes_for_redirections_and_ignores_fd_dups() {
        let (_dir, ctx) = test_ctx();
        let action = normalize_shell_command("ls > .git/hooks/pre-commit 2>&1", &ctx);
        let ToolAction::ShellExec {
            subcommands,
            synthetic_writes,
            parse_status,
            ..
        } = action
        else {
            panic!("expected ShellExec");
        };
        assert_eq!(parse_status, ParseStatus::Exact);
        assert_eq!(subcommands.len(), 1);
        assert_eq!(subcommands[0].argv, vec!["ls"]);
        assert_eq!(synthetic_writes.len(), 1);
        match &synthetic_writes[0] {
            ToolAction::FileWrite {
                is_sensitive,
                in_workspace,
                ..
            } => {
                assert!(*is_sensitive);
                assert!(*in_workspace);
            }
            other => panic!("expected FileWrite, got {other:?}"),
        }
    }

    #[test]
    fn detects_dangerous_flags_across_tools() {
        let (_dir, ctx) = test_ctx();
        for (cmd, expected_flag) in [
            ("git -c core.pager='sh -c id' log", "git:-c"),
            ("find . -name '*.rs' -exec rm {} \\;", "find:-exec"),
            (
                "tar --checkpoint-action=exec=sh -cf a.tar .",
                "tar:--checkpoint-action",
            ),
            ("sed -i 's/a/b/' file.txt", "sed:-i"),
            ("awk '{system(\"id\")}' file.txt", "awk:system()"),
        ] {
            let ToolAction::ShellExec { subcommands, .. } = normalize_shell_command(cmd, &ctx)
            else {
                panic!("expected ShellExec");
            };
            assert!(
                subcommands[0]
                    .dangerous_flags
                    .iter()
                    .any(|f| f == expected_flag),
                "command `{cmd}` missing expected flag `{expected_flag}`; got {:?}",
                subcommands[0].dangerous_flags
            );
        }
    }

    #[test]
    fn handles_deep_nesting_and_oversized_commands_without_panicking() {
        let (_dir, ctx) = test_ctx();
        let deep = format!("{}echo hi{}", "$( ".repeat(150), " )".repeat(150));
        let ToolAction::ShellExec { parse_status, .. } = normalize_shell_command(&deep, &ctx)
        else {
            panic!("expected ShellExec");
        };
        assert!(matches!(parse_status, ParseStatus::Ambiguous { .. }));

        let huge = "a".repeat(MAX_COMMAND_BYTES + 1024);
        let ToolAction::ShellExec { parse_status, .. } = normalize_shell_command(&huge, &ctx)
        else {
            panic!("expected ShellExec");
        };
        assert!(matches!(parse_status, ParseStatus::Ambiguous { .. }));
    }
}
