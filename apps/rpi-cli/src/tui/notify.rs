//! Terminal notifications (OSC 9 desktop banner / BEL fallback) for unfocused approval waits.
use std::{
    env,
    io::{self, Write},
};

const MAX_TITLE_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotifyMode {
    Auto,
    Osc9,
    Bel,
    Off,
}

impl NotifyMode {
    fn from_env() -> Self {
        match env::var("RPI_TUI_NOTIFY")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("off" | "none" | "0" | "false") => Self::Off,
            Some("bel" | "bell") => Self::Bel,
            Some("osc9") => Self::Osc9,
            _ => Self::Auto,
        }
    }
}

fn sanitize_osc_payload(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control() || c == '\x1b' || c == '\x07' || c == ';' {
            if c == '\n' || c == '\r' || c == '\t' {
                out.push(' ');
            }
            continue;
        }
        out.push(c);
        if out.chars().count() >= MAX_TITLE_CHARS {
            break;
        }
    }
    out.trim().to_owned()
}

fn supports_osc9(term_program: Option<&str>, has_kitty_window: bool) -> bool {
    if has_kitty_window {
        return true;
    }
    let Some(program) = term_program else {
        return false;
    };
    let lower = program.to_ascii_lowercase();
    lower.contains("ghostty")
        || lower.contains("iterm")
        || lower.contains("wezterm")
        || lower.contains("kitty")
        || lower.contains("warp")
}

pub(super) fn format_sequence(
    mode: NotifyMode,
    term_program: Option<&str>,
    has_kitty_window: bool,
    title: &str,
) -> Option<String> {
    match mode {
        NotifyMode::Off => None,
        NotifyMode::Bel => Some("\x07".to_owned()),
        NotifyMode::Osc9 => Some(osc9_frame(title)),
        NotifyMode::Auto => {
            if supports_osc9(term_program, has_kitty_window) {
                Some(osc9_frame(title))
            } else {
                Some("\x07".to_owned())
            }
        }
    }
}

fn osc9_frame(title: &str) -> String {
    let clean = sanitize_osc_payload(title);
    let body = if clean.is_empty() {
        "rpi: Permission required".to_owned()
    } else {
        format!("rpi: Permission required - {clean}")
    };
    format!("\x1b]9;{body}\x07")
}

pub(super) fn approval_requested(title: &str) {
    let mode = NotifyMode::from_env();
    let term_program = env::var("TERM_PROGRAM").ok();
    let has_kitty = env::var_os("KITTY_WINDOW_ID").is_some();
    if let Some(seq) = format_sequence(mode, term_program.as_deref(), has_kitty, title) {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(seq.as_bytes());
        let _ = stdout.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_uses_osc9_on_modern_terminals_and_falls_back_to_bel() {
        assert_eq!(
            format_sequence(
                NotifyMode::Auto,
                Some("ghostty"),
                false,
                "Run shell command"
            )
            .as_deref(),
            Some("\x1b]9;rpi: Permission required - Run shell command\x07")
        );
        assert_eq!(
            format_sequence(
                NotifyMode::Auto,
                Some("Apple_Terminal"),
                false,
                "Run shell command"
            )
            .as_deref(),
            Some("\x07")
        );
        assert_eq!(
            format_sequence(NotifyMode::Off, Some("ghostty"), true, "Run shell command"),
            None
        );
    }

    #[test]
    fn osc9_strips_control_sequences_to_prevent_terminal_injection() {
        let seq = format_sequence(
            NotifyMode::Osc9,
            None,
            false,
            "Run\x07\x1b]52;c;evil\x07cmd\nline2",
        )
        .unwrap();
        assert!(seq.starts_with("\x1b]9;"));
        assert!(seq.ends_with('\x07'));
        let payload = &seq["\x1b]9;".len()..seq.len() - 1];
        assert!(!payload.contains('\x1b'));
        assert!(!payload.contains('\x07'));
        assert!(!payload.contains(';'));
        assert!(!payload.contains('\n'));
    }
}
