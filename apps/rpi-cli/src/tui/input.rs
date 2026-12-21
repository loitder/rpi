use super::transcript::sanitize;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Submit(String),
    Approve(rpi_protocol::ApprovalId, rpi_protocol::ApprovalReply),
    CyclePermissionMode,
    SetPermissionMode(rpi_protocol::PermissionModeDto),
    SetWorkspaceTrust(rpi_protocol::WorkspaceTrustActionDto),
    RevokeGrant(String),
    ClearGrants,
    RefreshPermissions,
    Cancel,
    Exit,
    NewSession,
    NextSession,
    ResumeSession(rpi_protocol::SessionId),
    RefreshSessions {
        scope: super::sessions::SessionScope,
        include_archived: bool,
        query: Option<String>,
    },
    ForkSession {
        session_id: rpi_protocol::SessionId,
        from_item_id: Option<rpi_protocol::ItemId>,
    },
    CheckoutNode(Option<rpi_protocol::ItemId>),
    RenameSession {
        session_id: rpi_protocol::SessionId,
        title: String,
    },
    ArchiveSession {
        session_id: rpi_protocol::SessionId,
        archived: bool,
    },
    DeleteSession(rpi_protocol::SessionId),
    ScrollUp,
    ScrollDown,
    ScrollLines(i16),
    ToggleBrowse,
    LeaveBrowse,
    SelectTool(i16),
    ToggleTool,
    ToggleDetails,
    Click(u16, u16),
    Changed,
    None,
}

pub(super) struct Editor {
    pub area: TextArea<'static>,
    history: Vec<String>,
    index: Option<usize>,
    draft: String,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            area: textarea(""),
            history: Vec::new(),
            index: None,
            draft: String::new(),
        }
    }
}

fn textarea(text: &str) -> TextArea<'static> {
    let mut area = TextArea::from(text.split('\n'));
    area.set_wrap_mode(WrapMode::WordOrGlyph);
    area.move_cursor(CursorMove::Bottom);
    area.move_cursor(CursorMove::End);
    area
}

impl Editor {
    pub fn replace(&mut self, text: &str) {
        self.area.select_all();
        self.area.insert_str(text);
        self.area.move_cursor(CursorMove::Bottom);
        self.area.move_cursor(CursorMove::End);
        self.index = None;
        self.draft.clear();
    }

    pub fn event(&mut self, event: Event) -> Action {
        let key = match event {
            Event::Paste(text) => {
                self.area
                    .insert_str(sanitize(&text.replace("\r\n", "\n").replace('\r', "\n")));
                return Action::Changed;
            }
            Event::Resize(_, _) => return Action::Changed,
            Event::Mouse(mouse) => {
                return match mouse.kind {
                    MouseEventKind::ScrollUp => Action::ScrollLines(-3),
                    MouseEventKind::ScrollDown => Action::ScrollLines(3),
                    MouseEventKind::Down(MouseButton::Left) => {
                        Action::Click(mouse.column, mouse.row)
                    }
                    _ => Action::None,
                };
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => return Action::None,
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::F(6) => Action::ToggleBrowse,
            KeyCode::Char('o') if control => Action::ToggleDetails,
            KeyCode::Char('c') if control => Action::Cancel,
            KeyCode::Char('n') if control => Action::NewSession,
            KeyCode::BackTab => Action::CyclePermissionMode,
            KeyCode::Tab => Action::NextSession,
            KeyCode::Char('d')
                if control && self.area.lines().len() == 1 && self.area.lines()[0].is_empty() =>
            {
                Action::Exit
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                self.area.insert_newline();
                Action::Changed
            }
            KeyCode::Enter => {
                let text = self.area.lines().join("\n");
                if text.trim().is_empty() {
                    return Action::None;
                }
                self.history.push(text.clone());
                self.index = None;
                self.draft.clear();
                self.area = textarea("");
                Action::Submit(text)
            }
            KeyCode::PageUp => Action::ScrollUp,
            KeyCode::PageDown => Action::ScrollDown,
            KeyCode::Up
                if key.modifiers.is_empty()
                    && self.area.cursor().0 == 0
                    && !self.history.is_empty() =>
            {
                if self.index.is_none() {
                    self.draft = self.area.lines().join("\n");
                }
                let index = self.index.unwrap_or(self.history.len()).saturating_sub(1);
                self.index = Some(index);
                self.area = textarea(&self.history[index]);
                Action::Changed
            }
            KeyCode::Down
                if key.modifiers.is_empty()
                    && self.area.cursor().0 + 1 == self.area.lines().len() =>
            {
                if let Some(index) = self.index {
                    if index + 1 < self.history.len() {
                        self.index = Some(index + 1);
                        self.area = textarea(&self.history[index + 1]);
                    } else {
                        self.index = None;
                        self.area = textarea(&self.draft);
                    }
                    Action::Changed
                } else {
                    self.area.input(key);
                    Action::Changed
                }
            }
            KeyCode::Char(c) if c.is_control() => Action::None,
            _ => {
                self.area.input(key);
                Action::Changed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn paste_is_atomic_and_shortcuts_precede_editor_bindings() {
        let mut editor = Editor::default();
        assert_eq!(
            editor.event(Event::Paste("你好 e\u{301} 👨‍👩‍👧‍👦\n/code\x1b[2J".into())),
            Action::Changed
        );
        assert_eq!(editor.area.lines().len(), 2);
        assert!(!editor.area.lines().join("\n").contains('\x1b'));
        assert_eq!(
            editor.event(key(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Action::NewSession
        );
        assert_eq!(
            editor.event(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::Cancel
        );
        assert!(matches!(
            editor.event(key(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Submit(_)
        ));
        assert_eq!(
            editor.event(key(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Action::Exit
        );
    }

    #[test]
    fn unicode_editing_and_undo_are_owned_by_textarea() {
        let mut editor = Editor::default();
        editor.event(Event::Paste("你好 e\u{301} 😀".into()));
        editor.event(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(editor.area.lines(), ["你好 e\u{301} "]);
        editor.event(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(editor.area.lines(), ["你好 e\u{301} 😀"]);
        editor.event(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(editor.area.lines(), ["你好 e\u{301} "]);
    }

    #[test]
    fn history_restores_draft_and_multiline_navigation_stays_inside_editor() {
        let mut editor = Editor::default();
        editor.event(Event::Paste("first".into()));
        editor.event(key(KeyCode::Enter, KeyModifiers::NONE));
        editor.event(Event::Paste("draft".into()));
        editor.event(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(editor.area.lines(), ["first"]);
        editor.event(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(editor.area.lines(), ["draft"]);
        editor.event(key(KeyCode::Enter, KeyModifiers::ALT));
        editor.event(Event::Paste("second".into()));
        editor.event(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(editor.area.lines(), ["draft", "second"]);
    }

    #[test]
    fn mouse_wheel_scrolls_output_without_recalling_history_or_changing_draft() {
        let mut editor = Editor::default();
        editor.event(Event::Paste("previous question".into()));
        editor.event(key(KeyCode::Enter, KeyModifiers::NONE));
        editor.event(Event::Paste("current draft".into()));
        let cursor = editor.area.cursor();
        for (kind, expected) in [
            (MouseEventKind::ScrollUp, Action::ScrollLines(-3)),
            (MouseEventKind::ScrollDown, Action::ScrollLines(3)),
            (MouseEventKind::Moved, Action::None),
        ] {
            assert_eq!(
                editor.event(Event::Mouse(MouseEvent {
                    kind,
                    column: 5,
                    row: 5,
                    modifiers: KeyModifiers::NONE,
                })),
                expected
            );
            assert_eq!(editor.area.lines(), ["current draft"]);
            assert_eq!(editor.area.cursor(), cursor);
            assert_eq!(
                editor.index, None,
                "mouse wheel must not select input history"
            );
        }
    }
}
