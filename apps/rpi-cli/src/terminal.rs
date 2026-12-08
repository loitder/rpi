//! Full-screen local terminal rendering and UTF-8 input without an extra runtime.
use rpi_agent::AgentMessage;
use rpi_ai::{AssistantContent, Message, UserContent};
use rpi_harness::SessionView;
use rpi_protocol::DisplayEvent;
use std::{
    io::{self, IsTerminal, Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
    Character(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    PageUp,
    PageDown,
    Cancel,
    EndOfInput,
    NewSession,
    NextSession,
    Clear,
}

#[derive(Default)]
struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    fn push(&mut self, byte: u8) -> Option<Key> {
        if self.pending.first() == Some(&27) {
            self.pending.push(byte);
            let key = match self.pending.as_slice() {
                b"\x1b[A" => Some(Key::Up),
                b"\x1b[B" => Some(Key::Down),
                b"\x1b[C" => Some(Key::Right),
                b"\x1b[D" => Some(Key::Left),
                b"\x1b[H" | b"\x1b[1~" => Some(Key::Home),
                b"\x1b[F" | b"\x1b[4~" => Some(Key::End),
                b"\x1b[3~" => Some(Key::Delete),
                b"\x1b[5~" => Some(Key::PageUp),
                b"\x1b[6~" => Some(Key::PageDown),
                _ => None,
            };
            if key.is_some() || byte.is_ascii_alphabetic() || byte == b'~' || self.pending.len() > 8
            {
                self.pending.clear();
            }
            return key;
        }
        if !self.pending.is_empty() {
            self.pending.push(byte);
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    let key = text.chars().next().map(Key::Character);
                    self.pending.clear();
                    return key;
                }
                Err(error) if error.error_len().is_none() => return None,
                Err(_) => {
                    self.pending.clear();
                    return None;
                }
            }
        }
        match byte {
            27 => {
                self.pending.push(byte);
                None
            }
            b'\n' | b'\r' => Some(Key::Enter),
            3 => Some(Key::Cancel),
            4 => Some(Key::EndOfInput),
            14 => Some(Key::NewSession),
            9 => Some(Key::NextSession),
            12 => Some(Key::Clear),
            1 => Some(Key::Home),
            5 => Some(Key::End),
            8 | 127 => Some(Key::Backspace),
            byte if byte.is_ascii_control() => None,
            byte if byte.is_ascii() => Some(Key::Character(char::from(byte))),
            byte => {
                self.pending.push(byte);
                None
            }
        }
    }
}

pub(crate) struct Terminal {
    original_mode: String,
    rows: usize,
    columns: usize,
    size_checked: Instant,
    input: String,
    cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    draft_input: String,
    notices: Vec<String>,
    streaming: String,
    scroll: usize,
}

impl Terminal {
    pub(crate) fn enter() -> io::Result<Self> {
        if !cfg!(unix) || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--tui requires a Unix terminal on stdin and stdout",
            ));
        }
        let mode = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()?;
        if !mode.status.success() {
            return Err(io::Error::other("could not read terminal mode"));
        }
        let original_mode = String::from_utf8_lossy(&mode.stdout).trim().to_owned();
        let raw = Command::new("stty")
            .args(["raw", "-echo"])
            .stdin(Stdio::inherit())
            .status()?;
        if !raw.success() {
            return Err(io::Error::other("could not enter terminal raw mode"));
        }
        let mut terminal = Self {
            original_mode,
            rows: 24,
            columns: 80,
            size_checked: Instant::now() - Duration::from_secs(2),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_index: None,
            draft_input: String::new(),
            notices: Vec::new(),
            streaming: String::new(),
            scroll: 0,
        };
        terminal.update_size();
        write!(io::stdout(), "\x1b[?1049h\x1b[?25l\x1b[2J")?;
        io::stdout().flush()?;
        Ok(terminal)
    }

    pub(crate) fn input() -> mpsc::Receiver<io::Result<Key>> {
        let (sender, receiver) = mpsc::channel(128);
        std::thread::spawn(move || {
            let mut decoder = Decoder::default();
            let mut stdin = io::stdin().lock();
            loop {
                let mut byte = [0];
                match stdin.read(&mut byte) {
                    Ok(0) => {
                        let _ = sender.blocking_send(Ok(Key::EndOfInput));
                        break;
                    }
                    Ok(_) => {
                        if let Some(key) = decoder.push(byte[0])
                            && sender.blocking_send(Ok(key)).is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.blocking_send(Err(error));
                        break;
                    }
                }
            }
        });
        receiver
    }

    pub(crate) fn edit(&mut self, key: Key) -> Option<String> {
        match key {
            Key::Character(character) if self.input.len() < 64 * 1024 => {
                self.input.insert(self.cursor, character);
                self.cursor += character.len_utf8();
            }
            Key::Backspace if self.cursor > 0 => {
                let previous = self.input[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(index, _)| index);
                self.input.drain(previous..self.cursor);
                self.cursor = previous;
            }
            Key::Delete if self.cursor < self.input.len() => {
                let length = self.input[self.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                self.input.drain(self.cursor..self.cursor + length);
            }
            Key::Left => {
                self.cursor = self.input[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(index, _)| index)
            }
            Key::Right => {
                self.cursor += self.input[self.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
            }
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.input.len(),
            Key::Enter => {
                let text = std::mem::take(&mut self.input);
                self.cursor = 0;
                self.history_index = None;
                self.scroll = 0;
                if !text.trim().is_empty() {
                    self.history.push(text.clone());
                }
                return Some(text);
            }
            Key::Up if !self.history.is_empty() => {
                if self.history_index.is_none() {
                    self.draft_input.clone_from(&self.input);
                }
                let index = self
                    .history_index
                    .unwrap_or(self.history.len())
                    .saturating_sub(1);
                self.history_index = Some(index);
                self.input.clone_from(&self.history[index]);
                self.cursor = self.input.len();
            }
            Key::Down => {
                if let Some(index) = self.history_index {
                    if index + 1 < self.history.len() {
                        self.history_index = Some(index + 1);
                        self.input.clone_from(&self.history[index + 1]);
                    } else {
                        self.history_index = None;
                        self.input.clone_from(&self.draft_input);
                    }
                    self.cursor = self.input.len();
                }
            }
            Key::PageUp => self.scroll = self.scroll.saturating_add(self.rows.saturating_sub(6)),
            Key::PageDown => self.scroll = self.scroll.saturating_sub(self.rows.saturating_sub(6)),
            Key::Clear => {
                self.notices.clear();
                self.scroll = 0;
            }
            _ => {}
        }
        None
    }

    pub(crate) fn input_is_empty(&self) -> bool {
        self.input.is_empty()
    }

    pub(crate) fn notice(&mut self, text: &str) {
        self.notices.extend(text.lines().map(sanitize));
        if self.notices.len() > 200 {
            self.notices.drain(..self.notices.len() - 200);
        }
    }

    pub(crate) fn event(&mut self, event: &DisplayEvent) {
        match event {
            DisplayEvent::TextDelta { text, .. } => {
                if self.streaming.len() < 128 * 1024 {
                    self.streaming.push_str(text);
                }
            }
            DisplayEvent::ToolPreparing { name, .. } => {
                self.streaming.clear();
                self.notice(&format!("[{name}] preparing"));
            }
            DisplayEvent::ToolProgress { update, .. } => {
                if let Some(text) = update["text"].as_str() {
                    self.notice(text);
                }
            }
            DisplayEvent::ToolSettled { name, is_error, .. } => self.notice(&format!(
                "[{name}] {}",
                if *is_error { "failed" } else { "finished" }
            )),
            DisplayEvent::RunSettled(_) => self.streaming.clear(),
            DisplayEvent::ModelRetry { retry, reason, .. } => {
                self.streaming.clear();
                self.notice(&format!("Model retry {retry}: {reason}"));
            }
            _ => {}
        }
    }

    pub(crate) fn reset(&mut self) {
        self.notices.clear();
        self.streaming.clear();
        self.scroll = 0;
    }

    pub(crate) fn draw(
        &mut self,
        view: &SessionView,
        sessions: &[(String, String)],
    ) -> io::Result<()> {
        self.update_size();
        let rows = self.rows.max(8);
        let columns = self.columns.max(24);
        let sidebar = if columns >= 72 { 24 } else { 0 };
        let body_width = columns.saturating_sub(sidebar).max(20);
        let mut lines = Vec::new();
        for message in &view.messages {
            match message {
                AgentMessage::Model(Message::User(message)) => {
                    let text = message
                        .content
                        .iter()
                        .filter_map(|content| {
                            if let UserContent::Text(text) = content {
                                Some(text.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    lines.extend(wrap(&format!("You: {text}"), body_width));
                }
                AgentMessage::Model(Message::Assistant(message)) => {
                    let text = message.text();
                    if !text.is_empty() {
                        lines.extend(wrap(&format!("Assistant: {text}"), body_width));
                    }
                    for content in &message.content {
                        if let AssistantContent::ToolCall(call) = content {
                            lines.extend(wrap(
                                &format!("Tool: {} ({})", call.name, call.id),
                                body_width,
                            ));
                        }
                    }
                }
                AgentMessage::Model(Message::ToolResult(message)) => {
                    lines.extend(wrap(
                        &format!(
                            "{} {}: {}",
                            if message.is_error { "Error" } else { "Result" },
                            message.tool_call_id,
                            message.content
                        ),
                        body_width,
                    ));
                }
                AgentMessage::Custom { kind, .. } => {
                    lines.extend(wrap(&format!("[{kind}]"), body_width))
                }
                _ => {}
            }
        }
        for notice in &self.notices {
            lines.extend(wrap(notice, body_width));
        }
        if !self.streaming.is_empty() {
            lines.extend(wrap(
                &format!("Assistant (streaming): {}", self.streaming),
                body_width,
            ));
        }
        if lines.is_empty() {
            lines.push("Enter a task, or /help for commands.".into());
        }
        let body_height = rows.saturating_sub(4);
        self.scroll = self.scroll.min(lines.len().saturating_sub(body_height));
        let end = lines.len().saturating_sub(self.scroll);
        let start = end.saturating_sub(body_height);
        let shown = &lines[start..end];
        let mut frame = String::from("\x1b[?25l\x1b[H");
        frame.push_str(&fit(
            &format!(
                " rpi | {:?} | {} | record {} | {} messages",
                view.status,
                view.session_id,
                view.record_seq,
                view.messages.len()
            ),
            columns,
        ));
        frame.push_str("\r\n");
        frame.push_str(&fit(
            &format!(
                " {} | run {:?} | last {:?}",
                view.cwd.display(),
                view.active_run.map(|run| run.0),
                view.last_run.as_ref().map(|run| run.outcome)
            ),
            columns,
        ));
        frame.push_str("\r\n");
        for index in 0..body_height {
            if sidebar > 0 {
                let label = if index == 0 {
                    " Sessions (Tab)".into()
                } else if let Some((id, status)) = sessions.get(index - 1) {
                    format!(
                        "{} {} {}",
                        if id == &view.session_id.to_string() {
                            ">"
                        } else {
                            " "
                        },
                        tail(id, 11),
                        status
                    )
                } else {
                    String::new()
                };
                frame.push_str(&fit(&label, sidebar - 3));
                frame.push_str(" | ");
            }
            frame.push_str(&fit(
                shown.get(index).map_or("", String::as_str),
                body_width,
            ));
            frame.push_str("\x1b[K\r\n");
        }
        frame.push_str(&fit(
            " Ctrl+C cancel/exit | Ctrl+N new | PgUp/PgDn scroll | /help",
            columns,
        ));
        frame.push_str("\r\n");
        let available = columns.saturating_sub(3);
        let prefix = &self.input[..self.cursor];
        let mut offset = 0;
        while width(&prefix[offset..]) >= available && offset < prefix.len() {
            offset += prefix[offset..].chars().next().map_or(0, char::len_utf8);
        }
        frame.push_str("> ");
        frame.push_str(&fit(&self.input[offset..], available));
        frame.push_str("\x1b[K");
        let cursor_column = 3 + width(&prefix[offset..]);
        frame.push_str(&format!("\x1b[{rows};{cursor_column}H\x1b[?25h"));
        let mut stdout = io::stdout().lock();
        stdout.write_all(frame.as_bytes())?;
        stdout.flush()
    }

    fn update_size(&mut self) {
        if self.size_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.size_checked = Instant::now();
        if let Ok(size) = Command::new("stty")
            .arg("size")
            .stdin(Stdio::inherit())
            .output()
        {
            let text = String::from_utf8_lossy(&size.stdout);
            let mut dimensions = text
                .split_whitespace()
                .filter_map(|value| value.parse::<usize>().ok());
            if let (Some(rows), Some(columns)) = (dimensions.next(), dimensions.next())
                && rows >= 8
                && columns >= 24
            {
                self.rows = rows;
                self.columns = columns;
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = Command::new("stty")
            .arg(&self.original_mode)
            .stdin(Stdio::inherit())
            .status();
        let _ = write!(io::stdout(), "\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}

fn sanitize(text: &str) -> String {
    text.chars()
        .filter_map(|character| match character {
            '\t' => Some(' '),
            character if character.is_control() => None,
            character => Some(character),
        })
        .collect()
}

fn character_width(character: char) -> usize {
    match u32::from(character) {
        0x0300..=0x036f | 0xfe00..=0xfe0f | 0x200b..=0x200f => 0,
        0x1100..=0x115f
        | 0x2329..=0x232a
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe10..=0xfe19
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

fn width(text: &str) -> usize {
    text.chars().map(character_width).sum()
}

fn fit(text: &str, maximum: usize) -> String {
    let clean = sanitize(text);
    let mut output = String::new();
    let mut used = 0;
    for character in clean.chars() {
        let size = character_width(character);
        if used + size > maximum {
            break;
        }
        output.push(character);
        used += size;
    }
    output.extend(std::iter::repeat_n(' ', maximum.saturating_sub(used)));
    output
}

fn wrap(text: &str, maximum: usize) -> Vec<String> {
    let mut output = Vec::new();
    for line in text.lines() {
        let mut row = String::new();
        let mut used = 0;
        for character in sanitize(line).chars() {
            let size = character_width(character);
            if used + size > maximum {
                output.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(character);
            used += size;
        }
        output.push(row);
    }
    output
}

fn tail(text: &str, count: usize) -> String {
    text.chars()
        .rev()
        .take(count)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_preserves_unicode_and_navigation_keys() {
        let mut decoder = Decoder::default();
        let keys: Vec<_> = "你\x1b[D好\x7f\r\x03"
            .bytes()
            .filter_map(|byte| decoder.push(byte))
            .collect();
        assert_eq!(
            keys,
            vec![
                Key::Character('你'),
                Key::Left,
                Key::Character('好'),
                Key::Backspace,
                Key::Enter,
                Key::Cancel
            ]
        );
    }

    #[test]
    fn terminal_text_drops_escape_controls_and_obeys_cjk_width() {
        assert_eq!(sanitize("safe\x1b[2J\rtext"), "safe[2Jtext");
        assert_eq!(fit("你好abc", 5), "你好a");
        assert_eq!(wrap("你好abc", 4), vec!["你好", "abc"]);
    }
}
