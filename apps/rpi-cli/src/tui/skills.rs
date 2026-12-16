use super::{
    input::{Action, Editor},
    transcript::sanitize,
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap},
};
use ratatui_textarea::{CursorMove, TextArea};
use rpi_protocol::ResourceEntry;
use std::{ops::Range, path::Path};
use unicode_segmentation::UnicodeSegmentation;

// Keep enough conversation visible above the input while offering useful choices.
const COMPLETION_ROWS: usize = 6;
const PANEL_WIDTH: u16 = 100;

#[derive(Default)]
pub(super) struct Skills {
    catalog: Vec<ResourceEntry>,
    panel: Option<Panel>,
    completion: Completion,
}

struct Panel {
    search: TextArea<'static>,
    matches: Vec<usize>,
    selected: usize,
    offset: usize,
    detail_scroll: u16,
    detail_height: u16,
    detail_limit: u16,
}

#[derive(Default)]
struct Completion {
    query: Option<String>,
    matches: Vec<usize>,
    selected: usize,
    dismissed: bool,
}

impl Skills {
    pub fn new(mut catalog: Vec<ResourceEntry>) -> Self {
        catalog.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            catalog,
            ..Self::default()
        }
    }

    pub fn open(&mut self, catalog: Vec<ResourceEntry>) {
        *self = Self::new(catalog);
        self.panel = Some(Panel {
            search: TextArea::default(),
            matches: (0..self.catalog.len()).collect(),
            selected: 0,
            offset: 0,
            detail_scroll: 0,
            detail_height: 1,
            detail_limit: 0,
        });
    }

    pub fn panel_open(&self) -> bool {
        self.panel.is_some()
    }

    pub fn close(&mut self) -> bool {
        self.panel.take().is_some()
    }

    pub fn sync(&mut self, editor: &Editor) {
        let query = name_context(editor).map(|(query, _)| query);
        if self.completion.query == query {
            return;
        }
        let matches = query.as_ref().map_or_else(Vec::new, |query| {
            let query = query.to_lowercase();
            self.catalog
                .iter()
                .enumerate()
                .filter(|(_, skill)| skill.name.to_lowercase().starts_with(&query))
                .map(|(index, _)| index)
                .collect()
        });
        self.completion = Completion {
            query,
            matches,
            ..Completion::default()
        };
    }

    pub fn completing(&self) -> bool {
        self.panel.is_none() && !self.completion.dismissed && !self.completion.matches.is_empty()
    }

    pub fn event(&mut self, event: &Event, editor: &mut Editor) -> Option<Action> {
        if self.panel.is_some() {
            return Some(self.panel_event(event, editor));
        }
        self.sync(editor);
        if !self.completing() {
            return None;
        }
        let Event::Key(key) = event else {
            return None;
        };
        if key.kind == KeyEventKind::Release || !key.modifiers.is_empty() {
            return None;
        }
        let completion = &mut self.completion;
        match key.code {
            KeyCode::Up => completion.selected = completion.selected.saturating_sub(1),
            KeyCode::Down => {
                completion.selected = (completion.selected + 1).min(completion.matches.len() - 1);
            }
            KeyCode::Esc => completion.dismissed = true,
            KeyCode::Enter | KeyCode::Tab => {
                let name = &self.catalog[completion.matches[completion.selected]].name;
                if let Some((_, range)) = name_context(editor) {
                    let mut text = editor.area.lines()[0].clone();
                    text.replace_range(range.clone(), name);
                    if range.end == editor.area.lines()[0].len() {
                        text.push(' ');
                    }
                    let column = ("/skill ".chars().count() + name.chars().count() + 1)
                        .min(u16::MAX as usize) as u16;
                    editor.replace(&text);
                    editor.area.move_cursor(CursorMove::Jump(0, column));
                    self.sync(editor);
                }
            }
            _ => return None,
        }
        Some(Action::Changed)
    }

    fn panel_event(&mut self, event: &Event, editor: &mut Editor) -> Action {
        let panel = self.panel.as_mut().expect("panel is open");
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => return Action::None,
            Event::Key(key)
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)) =>
            {
                self.close();
                self.sync(editor);
                return Action::Changed;
            }
            Event::Key(key) if key.code == KeyCode::Tab => return Action::NextSession,
            Event::Key(key)
                if key.code == KeyCode::Char('n')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                return Action::NewSession;
            }
            Event::Key(key) => match key.code {
                KeyCode::Enter => {
                    if let Some(index) = panel.matches.get(panel.selected) {
                        editor.replace(&format!("/skill {} ", self.catalog[*index].name));
                        self.close();
                        self.sync(editor);
                    }
                    return Action::Changed;
                }
                KeyCode::Up => panel.select(-1),
                KeyCode::Down => panel.select(1),
                KeyCode::PageUp => {
                    panel.detail_scroll = panel.detail_scroll.saturating_sub(panel.detail_height);
                }
                KeyCode::PageDown => {
                    panel.detail_scroll = panel
                        .detail_scroll
                        .saturating_add(panel.detail_height)
                        .min(panel.detail_limit);
                }
                KeyCode::Char('d' | 'm') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Action::None;
                }
                KeyCode::Char('\n' | '\r') => return Action::None,
                _ => {
                    panel.search.input(*key);
                    panel.filter(&self.catalog);
                }
            },
            Event::Paste(text) => {
                // Searching never pastes a second line into the underlying command editor.
                let first = text.split(['\r', '\n']).next().unwrap_or_default();
                panel.search.insert_str(sanitize(first));
                panel.filter(&self.catalog);
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => panel.select(-3),
                MouseEventKind::ScrollDown => panel.select(3),
                _ => return Action::None,
            },
            Event::Resize(_, _) => {}
            _ => return Action::None,
        }
        Action::Changed
    }

    pub fn draw_panel(&mut self, frame: &mut Frame, cwd: &Path) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        let screen = frame.area();
        let area = screen.inner(Margin::new(2, 1));
        let width = area.width.min(PANEL_WIDTH);
        let area = Rect::new(
            area.x + (area.width - width) / 2,
            area.y,
            width,
            area.height,
        );
        frame.render_widget(Clear, area);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .padding(Padding::horizontal(1))
            .title(format!(
                " Skills · {} / {} ",
                panel.matches.len(),
                self.catalog.len()
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width < 20 || inner.height < 9 {
            frame.render_widget(Paragraph::new("Resize to browse skills.\nEsc close"), inner);
            return;
        }
        let detail_height = (inner.height / 3).clamp(3, 7);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(detail_height),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
        let search = Layout::horizontal([Constraint::Length(8), Constraint::Min(1)]).split(rows[0]);
        frame.render_widget(
            Paragraph::new("Search: ").style(Style::default().fg(MUTED)),
            search[0],
        );
        panel.search.set_placeholder_text("Search skills…");
        panel
            .search
            .set_placeholder_style(Style::default().fg(MUTED));
        panel.search.set_cursor_line_style(Style::default());
        panel
            .search
            .set_cursor_style(Style::default().fg(ACCENT).reversed());
        frame.render_widget(&panel.search, search[1]);

        let capacity = usize::from(rows[2].height);
        panel.offset = panel.offset.min(panel.selected);
        if panel.selected >= panel.offset + capacity {
            panel.offset = panel.selected + 1 - capacity;
        }
        if panel.matches.is_empty() {
            let message = if self.catalog.is_empty() {
                "No skills found. Add SKILL.md under .agents/skills or .rpi/skills."
            } else {
                "No matching skills. Try another search."
            };
            frame.render_widget(
                Paragraph::new(message)
                    .style(Style::default().fg(MUTED))
                    .wrap(Wrap { trim: false }),
                rows[2],
            );
        } else {
            let lines = panel
                .matches
                .iter()
                .enumerate()
                .skip(panel.offset)
                .take(capacity)
                .map(|(row, index)| {
                    let skill = &self.catalog[*index];
                    let source = Path::new(&skill.path)
                        .parent()
                        .and_then(Path::parent)
                        .map_or_else(String::new, |path| display_path(path, cwd));
                    skill_row(
                        &skill.name,
                        &source,
                        row == panel.selected,
                        rows[2].width,
                        screen.width >= 60,
                    )
                })
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines), rows[2]);
        }
        if let Some(index) = panel.matches.get(panel.selected) {
            let skill = &self.catalog[*index];
            let mut lines = vec![Line::styled(
                sanitize(&skill.name),
                Style::default().bold().fg(ACCENT),
            )];
            let desc = skill.description.as_deref().unwrap_or("");
            let description = if desc.trim().is_empty() {
                "No description provided.".into()
            } else {
                sanitize(desc)
            };
            lines.extend(description.lines().map(|line| Line::from(line.to_owned())));
            lines.push(Line::styled(
                format!("Path  {}", sanitize(&skill.path)),
                Style::default().fg(MUTED),
            ));
            let details = Paragraph::new(lines).wrap(Wrap { trim: false });
            panel.detail_height = rows[4].height;
            panel.detail_limit = details
                .line_count(rows[4].width)
                .saturating_sub(usize::from(rows[4].height))
                .min(u16::MAX as usize) as u16;
            panel.detail_scroll = panel.detail_scroll.min(panel.detail_limit);
            frame.render_widget(details.scroll((panel.detail_scroll, 0)), rows[4]);
        }
        let hints = if inner.width >= 68 {
            "↑↓ select · Enter use · PgUp/PgDn details · Esc close · Tab sessions"
        } else if inner.width >= 38 {
            "↑↓ select · Enter use · PgUp/PgDn details"
        } else {
            "↑↓ select · Enter use · Esc close"
        };
        frame.render_widget(
            Paragraph::new(ellipsize(hints, inner.width)).style(Style::default().fg(MUTED)),
            rows[6],
        );
    }

    pub fn completion_height(&self) -> u16 {
        if self.completing() {
            self.completion.matches.len().min(COMPLETION_ROWS) as u16 + 2
        } else {
            0
        }
    }

    pub fn draw_completion(&self, frame: &mut Frame, area: Rect) {
        if area.height < 3 || !self.completing() {
            return;
        }
        frame.render_widget(Clear, area);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(MUTED))
            .title(" Skills · ↑↓ select · Tab/Enter complete · Esc close ");
        let inner = block.inner(area);
        let capacity = usize::from(inner.height);
        let start = (self.completion.selected + 1).saturating_sub(capacity);
        let lines = self
            .completion
            .matches
            .iter()
            .enumerate()
            .skip(start)
            .take(capacity)
            .map(|(row, index)| {
                let skill = &self.catalog[*index];
                skill_row(
                    &skill.name,
                    skill.description.as_deref().unwrap_or(""),
                    row == self.completion.selected,
                    inner.width,
                    inner.width >= 50,
                )
            })
            .collect::<Vec<_>>();
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

impl Panel {
    fn select(&mut self, delta: i16) {
        let selected = self
            .selected
            .saturating_add_signed(isize::from(delta))
            .min(self.matches.len().saturating_sub(1));
        if self.selected != selected {
            self.selected = selected;
            self.detail_scroll = 0;
        }
    }

    fn filter(&mut self, catalog: &[ResourceEntry]) {
        let previous = self.matches.get(self.selected).copied();
        let query = self.search.lines()[0].to_lowercase();
        self.matches = catalog
            .iter()
            .enumerate()
            .filter(|(_, skill)| {
                skill.name.to_lowercase().contains(&query)
                    || skill
                        .description
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.matches
            .sort_by_key(|index| !catalog[*index].name.to_lowercase().starts_with(&query));
        self.selected = previous
            .and_then(|index| self.matches.iter().position(|item| *item == index))
            .unwrap_or(0);
        self.offset = 0;
        self.detail_scroll = 0;
    }
}

// Cursor columns are character offsets; replacement ranges are UTF-8 byte offsets.
fn name_context(editor: &Editor) -> Option<(String, Range<usize>)> {
    let [line] = editor.area.lines() else {
        return None;
    };
    let prefix = "/skill ";
    let rest = line.strip_prefix(prefix)?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let column = editor.area.cursor().1;
    if column < prefix.len() || column > prefix.len() + rest[..end].chars().count() {
        return None;
    }
    Some((rest[..end].into(), prefix.len()..prefix.len() + end))
}

fn display_path(path: &Path, cwd: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(cwd) {
        return if relative.as_os_str().is_empty() {
            ".".into()
        } else {
            sanitize(&relative.display().to_string())
        };
    }
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(relative) = path.strip_prefix(home)
    {
        return sanitize(&format!("~/{}", relative.display()));
    }
    sanitize(&path.display().to_string())
}

fn skill_row(name: &str, meta: &str, selected: bool, width: u16, show_meta: bool) -> Line<'static> {
    let available = width.saturating_sub(2);
    let name_width = if show_meta { available / 2 } else { available };
    let name = ellipsize(name, name_width);
    let padding = usize::from(name_width).saturating_sub(Span::raw(&name).width());
    let mut spans = vec![
        Span::styled(
            if selected { "› " } else { "  " },
            Style::default().fg(ACCENT),
        ),
        Span::styled(
            name,
            if selected {
                Style::default().fg(ACCENT).bold()
            } else {
                Style::default().bold()
            },
        ),
    ];
    if show_meta {
        spans.push(Span::raw(" ".repeat(padding + 2)));
        spans.push(Span::styled(
            ellipsize(meta, available.saturating_sub(name_width + 2)),
            Style::default().fg(MUTED),
        ));
    }
    Line::from(spans).style(if selected {
        Style::default().bg(Color::Indexed(236))
    } else {
        Style::default()
    })
}

fn ellipsize(text: &str, width: u16) -> String {
    let text = sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if Span::raw(&text).width() <= usize::from(width) {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut used = 0;
    for glyph in text.graphemes(true) {
        let columns = Span::raw(glyph).width();
        if used + columns >= usize::from(width) {
            break;
        }
        result.push_str(glyph);
        used += columns;
    }
    result.push('…');
    result
}

#[cfg(test)]
pub(super) fn fixture() -> Vec<ResourceEntry> {
    [
        ("other", "Review Rust code carefully."),
        ("rust-best-practices", "Write robust Rust. 编写可靠代码。"),
        ("rust-port", "Port code to Rust."),
        ("rust-review", "Review existing Rust code."),
    ]
    .into_iter()
    .map(|(name, description)| ResourceEntry {
        name: name.into(),
        description: Some(description.into()),
        path: format!("/workspace/.agents/skills/{name}/SKILL.md"),
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn dispatch(skills: &mut Skills, editor: &mut Editor, event: Event) -> Action {
        let action = skills
            .event(&event, editor)
            .unwrap_or_else(|| editor.event(event));
        skills.sync(editor);
        action
    }

    #[test]
    fn search_ranks_name_prefixes_preserves_selection_and_never_changes_the_draft() {
        let mut skills = Skills::default();
        let mut editor = Editor::default();
        editor.replace("original\n草稿 e\u{301} 👨‍👩‍👧‍👦");
        let cursor = editor.area.cursor();
        skills.open(fixture());
        dispatch(&mut skills, &mut editor, Event::Paste("RUST".into()));
        let panel = skills.panel.as_ref().unwrap();
        let names: Vec<_> = panel
            .matches
            .iter()
            .map(|i| skills.catalog[*i].name.as_str())
            .collect();
        assert_eq!(
            names,
            ["rust-best-practices", "rust-port", "rust-review", "other"]
        );
        dispatch(&mut skills, &mut editor, key(KeyCode::Up));
        dispatch(&mut skills, &mut editor, key(KeyCode::Up));
        dispatch(&mut skills, &mut editor, key(KeyCode::Char('-')));
        let panel = skills.panel.as_ref().unwrap();
        assert_eq!(
            skills.catalog[panel.matches[panel.selected]].name,
            "rust-port"
        );
        assert_eq!(editor.area.lines(), ["original", "草稿 e\u{301} 👨‍👩‍👧‍👦"]);
        assert_eq!(editor.area.cursor(), cursor);
        dispatch(&mut skills, &mut editor, key(KeyCode::Esc));
        assert!(!skills.panel_open());
        assert_eq!(editor.area.cursor(), cursor);
    }

    #[test]
    fn panel_zero_results_and_acceptance_do_not_submit_or_load_the_skill_file() {
        let mut skills = Skills::default();
        let mut editor = Editor::default();
        skills.open(fixture());
        dispatch(
            &mut skills,
            &mut editor,
            Event::Paste("missing\n/exit".into()),
        );
        assert_eq!(skills.panel.as_ref().unwrap().search.lines(), ["missing"]);
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Changed
        );
        assert!(skills.panel_open());
        assert_eq!(editor.area.lines(), [""]);
        let control_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(
            dispatch(&mut skills, &mut editor, control_c),
            Action::Changed
        );
        assert!(!skills.panel_open());
        skills.open(fixture());
        dispatch(&mut skills, &mut editor, Event::Paste("rust-port".into()));
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Changed
        );
        assert!(!skills.panel_open());
        assert!(!skills.completing());
        assert_eq!(editor.area.lines(), ["/skill rust-port "]);
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Submit("/skill rust-port ".into())
        );
    }

    #[test]
    fn completion_consumes_navigation_and_first_enter_but_keeps_arguments_opaque() {
        let mut skills = Skills::new(fixture());
        let mut editor = Editor::default();
        dispatch(
            &mut skills,
            &mut editor,
            Event::Paste("/skill RUST-".into()),
        );
        assert!(skills.completing());
        dispatch(&mut skills, &mut editor, key(KeyCode::Down));
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Changed
        );
        assert_eq!(editor.area.lines(), ["/skill rust-port "]);
        assert_eq!(editor.area.cursor(), (0, 17));
        assert!(!skills.completing());
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Tab)),
            Action::NextSession
        );

        let args = " \"a b\"  \\n\t$HOME  ";
        editor.replace(&format!("/skill rust-r{args}"));
        editor.area.move_cursor(CursorMove::Jump(0, 12));
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Tab)),
            Action::Changed
        );
        assert_eq!(editor.area.lines(), [format!("/skill rust-review{args}")]);
        assert!(!skills.completing());
        assert_eq!(
            dispatch(&mut skills, &mut editor, Event::Paste("\n第二行  ".into())),
            Action::Changed
        );
        assert!(!skills.completing());
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Submit(format!("/skill rust-review \n第二行  {}", &args[1..]))
        );
    }

    #[test]
    fn dismissing_completion_reopens_only_after_a_name_change_and_unknown_names_submit() {
        let mut skills = Skills::new(fixture());
        let mut editor = Editor::default();
        dispatch(&mut skills, &mut editor, Event::Paste("/skill rust".into()));
        dispatch(&mut skills, &mut editor, key(KeyCode::Esc));
        assert!(!skills.completing());
        skills.sync(&editor);
        assert!(!skills.completing());
        dispatch(&mut skills, &mut editor, key(KeyCode::Char('-')));
        assert!(skills.completing());
        let alt_enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(
            dispatch(&mut skills, &mut editor, alt_enter),
            Action::Changed
        );
        assert_eq!(editor.area.lines(), ["/skill rust-", ""]);
        assert!(!skills.completing());
        editor.replace("/skill unknown");
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Enter)),
            Action::Submit("/skill unknown".into())
        );
    }

    #[test]
    fn unicode_name_completion_uses_character_cursor_and_byte_replacement_offsets() {
        let mut catalog = fixture();
        catalog.push(ResourceEntry {
            name: "中文-review".into(),
            description: None,
            path: "/missing/SKILL.md".into(),
        });
        let mut skills = Skills::new(catalog);
        let mut editor = Editor::default();
        dispatch(&mut skills, &mut editor, Event::Paste("/skill 中文".into()));
        dispatch(&mut skills, &mut editor, key(KeyCode::Tab));
        assert_eq!(editor.area.lines(), ["/skill 中文-review "]);
        assert_eq!(editor.area.cursor(), (0, 17));
    }

    #[test]
    fn panel_layout_clamps_details_scroll_and_resizes_without_losing_search_or_selection() {
        let mut catalog = fixture();
        catalog[0].description = Some("长描述 e\u{301} 👨‍👩‍👧‍👦 Rust\n".repeat(40));
        let mut skills = Skills::default();
        let mut editor = Editor::default();
        skills.open(catalog);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| skills.draw_panel(frame, Path::new("/workspace")))
            .unwrap();
        for _ in 0..100 {
            dispatch(&mut skills, &mut editor, key(KeyCode::PageDown));
        }
        let panel = skills.panel.as_ref().unwrap();
        assert!(panel.detail_scroll > 0);
        assert_eq!(panel.detail_scroll, panel.detail_limit);
        terminal
            .draw(|frame| skills.draw_panel(frame, Path::new("/workspace")))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Path  /workspace/.agents/skills/other/SKILL.md"));
        dispatch(
            &mut skills,
            &mut editor,
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 10,
                row: 8,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert_eq!(skills.panel.as_ref().unwrap().selected, 3);
        assert_eq!(skills.panel.as_ref().unwrap().detail_scroll, 0);
        dispatch(&mut skills, &mut editor, Event::Paste("rust".into()));
        for (width, height) in [(140, 40), (80, 24), (45, 18), (20, 7), (1, 1), (100, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| skills.draw_panel(frame, Path::new("/workspace")))
                .unwrap();
            let panel = skills.panel.as_ref().unwrap();
            assert_eq!(panel.search.lines(), ["rust"]);
            assert_eq!(
                skills.catalog[panel.matches[panel.selected]].name,
                "rust-review"
            );
        }
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Esc)),
            Action::Changed
        );
    }

    #[test]
    fn single_row_preview_does_not_split_graphemes_or_emit_terminal_controls() {
        let value = "中文 e\u{301} 👨‍👩‍👧‍👦 👋🏽\n\x1b[2Jlong description";
        for width in 0..45 {
            let text = ellipsize(value, width);
            assert!(Span::raw(&text).width() <= usize::from(width));
            assert!(!text.contains(['\n', '\x1b']));
            assert!(!text.ends_with('\u{200d}'));
            let row = skill_row(value, value, true, width, width > 15);
            assert!(row.width() <= usize::from(width.max(2)));
        }
    }

    #[test]
    fn completion_scrolls_with_selection_and_shows_at_most_six_candidates() {
        let catalog = (0..15)
            .map(|index| ResourceEntry {
                name: format!("rust-{index:02}"),
                description: Some("A long description with 中文 e\u{301} 👨‍👩‍👧‍👦".repeat(4)),
                path: "/missing/SKILL.md".into(),
            })
            .collect();
        let mut skills = Skills::new(catalog);
        let mut editor = Editor::default();
        dispatch(&mut skills, &mut editor, Event::Paste("/skill ".into()));
        for _ in 0..10 {
            dispatch(&mut skills, &mut editor, key(KeyCode::Down));
        }
        assert_eq!(skills.completion_height(), 8);
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        terminal
            .draw(|frame| skills.draw_completion(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(!text.contains("rust-00"));
        assert!(text.contains("rust-10"));
        assert_eq!(text.matches("rust-").count(), 6);
        dispatch(&mut skills, &mut editor, key(KeyCode::Enter));
        assert_eq!(editor.area.lines(), ["/skill rust-10 "]);
    }

    #[test]
    fn empty_catalog_explains_how_to_add_skills_and_escape_still_closes() {
        let mut skills = Skills::default();
        skills.open(Vec::new());
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| skills.draw_panel(frame, Path::new("/workspace")))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("No skills found."));
        assert!(text.contains(".agents/skills"));
        let mut editor = Editor::default();
        assert_eq!(
            dispatch(&mut skills, &mut editor, key(KeyCode::Esc)),
            Action::Changed
        );
        assert!(!skills.panel_open());
    }
}
