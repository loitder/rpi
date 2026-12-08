use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

const ACCENT: Color = Color::Indexed(173);
const MUTED: Color = Color::DarkGray;
const CODE: Color = Color::Indexed(180);

/// Source locations travel with visual rows so resizing can restore the reader's place.
#[derive(Default)]
pub(super) struct Rendered {
    pub rows: Vec<Line<'static>>,
    pub sources: Vec<usize>,
}

pub(super) fn row_at(sources: &[usize], source: usize) -> usize {
    if source == 0 {
        return 0;
    }
    sources
        .partition_point(|offset| *offset <= source)
        .saturating_sub(1)
}

struct Glyph {
    text: String,
    style: Style,
    source: usize,
    width: usize,
}

struct List {
    next: Option<u64>,
    indent: usize,
}

struct Link {
    destination: String,
    label: String,
}

struct Renderer {
    width: usize,
    rendered: Rendered,
    glyphs: Vec<Glyph>,
    styles: Vec<Style>,
    lists: Vec<List>,
    items: Vec<String>,
    quotes: usize,
    links: Vec<Link>,
    code: bool,
    pending_gap: bool,
    source: usize,
}

/// Both drafts and committed messages use the same forgiving CommonMark parser.
pub(super) fn render(text: &str, width: u16, label: &str) -> Rendered {
    if width == 0 {
        return Rendered::default();
    }
    let mut renderer = Renderer {
        width: usize::from(width),
        rendered: Rendered::default(),
        glyphs: Vec::new(),
        styles: vec![Style::default()],
        lists: Vec::new(),
        items: Vec::new(),
        quotes: 0,
        links: Vec::new(),
        code: false,
        pending_gap: false,
        source: 0,
    };
    renderer.push(label, Style::default().fg(MUTED), 0..0);
    renderer.flush();
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        renderer.source = range.start;
        renderer.event(event, range);
    }
    renderer.flush();
    renderer.rendered
}

impl Renderer {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => self.begin_block(),
                Tag::Heading { .. } => {
                    self.begin_block();
                    self.styles.push(self.style().fg(ACCENT).bold());
                }
                Tag::BlockQuote(_) => {
                    self.begin_block();
                    self.quotes += 1;
                    self.styles.push(self.style().fg(MUTED));
                }
                Tag::List(next) => {
                    self.begin_block();
                    self.lists.push(List { next, indent: 2 });
                }
                Tag::Item => {
                    self.flush();
                    self.pending_gap = false;
                    let marker = if let Some(list) = self.lists.last_mut() {
                        let marker = match list.next {
                            Some(number) => {
                                list.next = Some(number.saturating_add(1));
                                format!("{number}. ")
                            }
                            None => "• ".into(),
                        };
                        list.indent = Span::raw(&marker).width();
                        marker
                    } else {
                        "• ".into()
                    };
                    self.items.push(marker);
                }
                Tag::CodeBlock(kind) => {
                    self.begin_block();
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("").to_owned()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.push(&format!("╭─ {language}"), Style::default().fg(MUTED), range);
                    self.flush();
                    self.code = true;
                }
                Tag::Emphasis => self.styles.push(self.style().italic()),
                Tag::Strong => self.styles.push(self.style().bold()),
                Tag::Strikethrough => self.styles.push(self.style().crossed_out()),
                // Keep table rows readable without committing to a wide grid.
                // Column sizing and narrow-screen field layouts can be added later.
                Tag::Table(_) => self.begin_block(),
                Tag::TableHead => {
                    self.styles.push(self.style().bold());
                    self.push("| ", self.style(), range.start..range.start);
                }
                Tag::TableRow => {
                    self.push("| ", self.style(), range.start..range.start);
                }
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    self.styles.push(self.style().fg(Color::Cyan).underlined());
                    self.links.push(Link {
                        destination: dest_url.into_string(),
                        label: String::new(),
                    });
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    self.flush();
                    self.pending_gap = true;
                }
                TagEnd::Heading(_) => {
                    self.flush();
                    self.styles.pop();
                    self.pending_gap = true;
                }
                TagEnd::BlockQuote(_) => {
                    self.flush();
                    self.quotes = self.quotes.saturating_sub(1);
                    self.styles.pop();
                    self.pending_gap = true;
                }
                TagEnd::Item => {
                    self.flush();
                    self.items.pop();
                    self.pending_gap = false;
                }
                TagEnd::List(_) => {
                    self.flush();
                    self.lists.pop();
                    self.pending_gap = self.items.is_empty();
                }
                TagEnd::CodeBlock => {
                    self.flush();
                    self.code = false;
                    self.push("╰─", Style::default().fg(MUTED), range.end..range.end);
                    self.flush();
                    self.pending_gap = true;
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    self.styles.pop();
                }
                TagEnd::Link | TagEnd::Image => {
                    self.styles.pop();
                    if let Some(link) = self.links.pop()
                        && link.destination != link.label
                        && !link.destination.is_empty()
                    {
                        self.push(
                            &format!(" ({})", link.destination),
                            Style::default().fg(MUTED),
                            range.end..range.end,
                        );
                    }
                }
                TagEnd::TableCell => self.push(" | ", self.style(), range.end..range.end),
                TagEnd::TableHead => {
                    self.flush();
                    self.styles.pop();
                }
                TagEnd::TableRow => self.flush(),
                TagEnd::Table => {
                    self.pending_gap = true;
                }
                _ => {}
            },
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                for link in &mut self.links {
                    link.label.push_str(&text);
                }
                if self.code {
                    self.code_text(&text, range);
                } else {
                    self.push(&text, self.style(), range);
                }
            }
            Event::Code(text) => {
                for link in &mut self.links {
                    link.label.push_str(&text);
                }
                self.push(&text, self.style().fg(CODE), range);
            }
            Event::SoftBreak => self.push(" ", self.style(), range),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.begin_block();
                self.push(
                    &"─".repeat(self.width.min(32)),
                    Style::default().fg(MUTED),
                    range,
                );
                self.flush();
                self.pending_gap = true;
            }
            Event::TaskListMarker(checked) => {
                self.push(if checked { "[x] " } else { "[ ] " }, self.style(), range)
            }
            _ => {}
        }
    }

    fn begin_block(&mut self) {
        self.flush();
        if self.pending_gap {
            self.rendered.rows.push(Line::default());
            self.rendered.sources.push(self.source);
            self.pending_gap = false;
        }
    }

    fn push(&mut self, text: &str, style: Style, range: Range<usize>) {
        for (offset, grapheme) in text.grapheme_indices(true) {
            if grapheme == "\n" || grapheme == "\r\n" {
                self.flush();
                continue;
            }
            // Model text and link destinations are untrusted terminal content.
            let text: String = grapheme
                .chars()
                .filter_map(|character| match character {
                    '\t' => Some(' '),
                    c if c.is_control() => None,
                    c => Some(c),
                })
                .collect();
            if !text.is_empty() {
                self.glyphs.push(Glyph {
                    width: Span::raw(&text).width(),
                    text,
                    style,
                    source: (range.start + offset).min(range.end),
                });
            }
        }
    }

    fn code_text(&mut self, text: &str, range: Range<usize>) {
        let mut column: usize = self.glyphs.iter().map(|glyph| glyph.width).sum();
        for (offset, grapheme) in text.grapheme_indices(true) {
            let location = (range.start + offset).min(range.end);
            if grapheme == "\n" || grapheme == "\r\n" {
                if self.glyphs.is_empty() {
                    self.emit(&[], false, location);
                } else {
                    self.flush();
                }
                column = 0;
            } else if grapheme == "\t" {
                let spaces = 4 - column % 4;
                self.push(
                    &" ".repeat(spaces),
                    Style::default().fg(CODE),
                    location..location,
                );
                column += spaces;
            } else {
                self.push(grapheme, Style::default().fg(CODE), location..range.end);
                column += Span::raw(grapheme).width();
            }
        }
    }

    fn prefix(&self, continuation: bool) -> String {
        let mut prefix = "│ ".repeat(self.quotes);
        for (index, marker) in self.items.iter().enumerate() {
            if index + 1 == self.items.len() && !marker.is_empty() && !continuation {
                prefix.push_str(marker);
            } else {
                let indent = self.lists.get(index).map_or(2, |list| list.indent);
                prefix.push_str(&" ".repeat(indent));
            }
        }
        if self.code {
            prefix.push_str(if continuation { "↪ " } else { "│ " });
        }
        // Leave room for a wide grapheme even in deeply nested narrow layouts.
        let limit = self.width.saturating_sub(2);
        prefix.chars().take(limit).collect()
    }

    fn flush(&mut self) {
        if !self.code {
            while self.glyphs.last().is_some_and(|glyph| glyph.text == " ") {
                self.glyphs.pop();
            }
        }
        if self.glyphs.is_empty() {
            return;
        }
        let glyphs = std::mem::take(&mut self.glyphs);
        let mut start = 0;
        let mut continuation = false;
        while start < glyphs.len() {
            let available = self
                .width
                .saturating_sub(Span::raw(self.prefix(continuation)).width());
            let mut end = start;
            let mut cells = 0;
            let mut last_space = None;
            while end < glyphs.len() && cells + glyphs[end].width <= available {
                if glyphs[end].text == " " {
                    last_space = Some(end);
                }
                cells += glyphs[end].width;
                end += 1;
            }
            // A grapheme wider than the entire terminal cannot be drawn intact.
            // Skip it as a unit rather than splitting a combining/ZWJ sequence.
            if end == start {
                start += 1;
                continue;
            }
            if !self.code
                && end < glyphs.len()
                && glyphs[end].text != " "
                && let Some(space) = last_space.filter(|space| *space > start)
            {
                end = space;
            }
            self.emit(&glyphs[start..end], continuation, glyphs[start].source);
            start = end;
            if !self.code {
                while start < glyphs.len() && glyphs[start].text == " " {
                    start += 1;
                }
            }
            continuation = true;
        }
        if let Some(marker) = self.items.last_mut() {
            marker.clear();
        }
    }

    fn emit(&mut self, glyphs: &[Glyph], continuation: bool, source: usize) {
        let prefix = self.prefix(continuation);
        let mut spans = Vec::new();
        if !prefix.is_empty() {
            spans.push(Span::styled(prefix, Style::default().fg(MUTED)));
        }
        for glyph in glyphs {
            if let Some(last) = spans.last_mut()
                && last.style == glyph.style
            {
                last.content.to_mut().push_str(&glyph.text);
            } else {
                spans.push(Span::styled(glyph.text.clone(), glyph.style));
            }
        }
        self.rendered.rows.push(Line::from(spans));
        self.rendered.sources.push(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;

    fn text(rendered: &Rendered) -> String {
        rendered
            .rows
            .iter()
            .map(|row| {
                row.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn styles_survive_wrapping_and_compose() {
        let rendered = render(
            "# 标题\n\n**bold *nested*** and `code` ~~gone~~",
            16,
            "Assistant",
        );
        let output = text(&rendered);
        assert!(output.contains("标题") && !output.contains("# "));
        assert!(!output.contains("**") && !output.contains('`'));
        let spans: Vec<_> = rendered.rows.iter().flat_map(|row| &row.spans).collect();
        assert!(spans.iter().any(|s| {
            s.content.contains("nested")
                && s.style
                    .add_modifier
                    .contains(Modifier::BOLD | Modifier::ITALIC)
        }));
        assert!(
            spans.iter().any(|s| s.content.contains("gone")
                && s.style.add_modifier.contains(Modifier::CROSSED_OUT))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.content.contains("code") && s.style.fg == Some(CODE))
        );
        assert!(rendered.rows.iter().all(|row| row.width() <= 16));
    }

    #[test]
    fn lists_quotes_links_and_tasks_keep_their_structure() {
        let rendered = render(
            "> 9. first item with a wrapped line\n>    - nested\n> 10. second\n\n- [x] done\n\n[site](https://example.com) <https://example.org>",
            24,
            "Assistant",
        );
        let output = text(&rendered);
        assert!(output.contains("│ 9. first item"), "{output}");
        assert!(output.contains("│    wrapped line"), "{output}");
        assert!(output.contains("│    • nested"), "{output}");
        assert!(output.contains("│ 10. second"), "{output}");
        assert!(output.contains("• [x] done"), "{output}");
        assert_eq!(output.matches("https://example.org").count(), 1);
        assert!(output.contains("https://example.com"));
        assert!(rendered.rows.iter().all(|row| row.width() <= 24));
    }

    #[test]
    fn incomplete_fences_preserve_indent_blank_lines_tabs_and_literal_markers() {
        let rendered = render(
            "```rust\n\tlet x = **literal**;\n\n  你好 e\u{301} 👨‍👩‍👧‍👦",
            18,
            "Assistant (streaming)",
        );
        let output = text(&rendered);
        assert!(output.contains("╭─ rust"));
        assert!(output.contains("│     let x"), "{output}");
        assert!(output.contains("↪ "), "{output}");
        let code = output
            .lines()
            .filter_map(|line| line.strip_prefix("│ ").or_else(|| line.strip_prefix("↪ ")))
            .collect::<String>();
        assert!(code.contains("**literal**"), "{output}");
        assert!(output.contains("\n│ \n"), "{output}");
        assert!(output.contains("e\u{301}") && output.contains("👨‍👩‍👧‍👦"));
        assert!(rendered.rows.iter().all(|row| row.width() <= 18));
    }

    #[test]
    fn source_locations_restore_wrapped_content_after_resize() {
        let input = "# Title\n\n> **alpha beta gamma delta epsilon zeta eta theta**\n\nlast";
        let narrow = render(input, 18, "Assistant");
        let row = narrow
            .rows
            .iter()
            .position(|row| row.spans.iter().any(|s| s.content.contains("epsilon")))
            .unwrap();
        let source = narrow.sources[row];
        let wide = render(input, 36, "Assistant");
        let restored = row_at(&wide.sources, source);
        assert!(wide.sources[restored] <= source);
        assert!(
            wide.sources
                .get(restored + 1)
                .is_none_or(|next| *next > source)
        );
        assert!(wide.sources.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn narrow_and_untrusted_content_is_bounded() {
        for width in [0, 1, 2, 4, 10] {
            let rendered = render(
                "> > - **你好 e\u{301} 👨‍👩‍👧‍👦**\n\n```\n\tfoo\u{1b}[2J\n```\n\n[x](https://example.com/long)",
                width,
                "Assistant",
            );
            assert!(
                rendered
                    .rows
                    .iter()
                    .all(|row| row.width() <= usize::from(width))
            );
            assert!(!text(&rendered).contains('\u{1b}'));
        }
        assert!(text(&render("alpha beta gamma", 10, "Assistant")).contains("alpha beta\ngamma"));
    }

    #[test]
    fn tables_keep_separate_rows_and_inline_styles() {
        let rendered = render(
            "| Name | Value |\n| --- | --- |\n| **first** | `one` |\n| second | two |",
            32,
            "Assistant",
        );
        let output = text(&rendered);
        assert!(output.contains("| Name | Value |"), "{output}");
        assert!(
            output.contains("| first | one |\n| second | two |"),
            "{output}"
        );
        assert!(rendered.sources.windows(2).all(|pair| pair[0] <= pair[1]));
        let narrow = render(
            "| a | b |\n| - | - |\n| 你好long | 👨‍👩‍👧‍👦value |",
            8,
            "Assistant",
        );
        assert!(narrow.rows.iter().all(|row| row.width() <= 8));
    }
}
