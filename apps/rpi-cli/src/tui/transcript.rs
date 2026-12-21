use super::{
    input::Action,
    markdown::{self, row_at},
    tool_block::{LiveOutput, ToolBlock, ToolKey, parts_text},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget, Wrap},
};
use rpi_protocol::{
    Item, ItemDelta, ItemId, ItemStatus, RunId, Sequence, ServerEvent, ServerEventPayload, Session,
    SessionId,
};
use std::collections::{BTreeMap, BTreeSet};

// Keep terminal controls out of both widget content and the input editor.
pub(super) fn sanitize(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' => Some(c),
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

struct Notice {
    id: usize,
    // Local command output belongs between the items observed at arrival.
    after_item: usize,
    text: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum BlockKey {
    Item(ItemId),
    Tool(ToolKey),
    Notice(usize),
}

enum ReadingAnchor {
    Block(BlockKey, usize),
    Draft(usize, String),
}

#[derive(PartialEq)]
enum Content {
    Text(String, Style),
    Markdown(String),
    Tool(Box<ToolBlock>),
}

struct Block {
    key: BlockKey,
    content: Content,
    rows: Vec<Line<'static>>,
    sources: Vec<usize>,
    dirty: bool,
    gap: usize,
}

#[derive(Default)]
pub(super) struct Transcript {
    session: Option<SessionId>,
    run: Option<RunId>,
    record: Option<Sequence>,
    observed_record: Option<Sequence>,
    event: Sequence,
    width: u16,
    item_count: usize,
    history_dirty: bool,
    blocks: Vec<Block>,
    offsets: Vec<usize>,
    history_height: usize,
    transient: Vec<Line<'static>>,
    transient_sources: Vec<usize>,
    rendered_draft: String,
    temporary_dirty: bool,
    thinking: String,
    text: String,
    live: BTreeMap<ToolKey, LiveOutput>,
    dirty_tools: BTreeSet<ToolKey>,
    expanded: BTreeMap<ToolKey, bool>,
    detailed: bool,
    browsing: bool,
    selected: Option<ToolKey>,
    viewport: Rect,
    // Preserve the block's screen row when disclosure changes its height.
    anchor: Option<(BlockKey, isize)>,
    notices: Vec<Notice>,
    notice_seq: usize,
    fragment: bool,
    // Absolute first visible row; None follows the bottom as content grows.
    top: Option<usize>,
    visible_top: usize,
    pub height: usize,
    #[cfg(test)]
    rebuilds: usize,
    #[cfg(test)]
    reflows: usize,
}

impl Transcript {
    pub fn has_temporary_content(&self) -> bool {
        !self.thinking.is_empty()
            || !self.text.is_empty()
            || !self.live.is_empty()
            || !self.notices.is_empty()
    }

    pub fn invalidate_history(&mut self) {
        self.history_dirty = true;
    }

    pub fn baseline(&mut self, session: &Session, items: &[Item]) {
        self.session = Some(session.id.clone());
        self.event = session.event_seq.unwrap_or(Sequence::ZERO);
        self.thinking.clear();
        self.text.clear();
        self.dirty_tools.extend(self.live.keys().cloned());
        self.live.clear();
        self.temporary_dirty = true;
        self.history_dirty = true;
        self.sync(session, items);
        self.fragment = session.active_run_id.is_some();
    }

    pub fn sync(&mut self, session: &Session, items: &[Item]) {
        if self.observed_record != Some(session.record_seq) || self.run != session.active_run_id {
            self.thinking.clear();
            self.text.clear();
            self.fragment = false;
            self.temporary_dirty = true;
        }
        if self.run != session.active_run_id {
            self.dirty_tools.extend(self.live.keys().cloned());
            self.live.clear();
        }
        self.observed_record = Some(session.record_seq);
        self.run = session.active_run_id.clone();
        if self.item_count != items.len() {
            self.history_dirty = true;
        }
        self.item_count = items.len();
    }

    pub fn notice(&mut self, text: &str) {
        self.notice_seq += 1;
        self.notices.push(Notice {
            id: self.notice_seq,
            after_item: self.item_count,
            text: sanitize(text),
        });
        if self.notices.len() > 200 {
            self.notices.remove(0);
        }
        self.history_dirty = true;
    }

    pub fn lagged(&mut self, session: &Session, items: &[Item]) {
        self.baseline(session, items);
        self.fragment = true;
        self.notice("Display updates skipped; committed history synchronized. Following draft is a fragment.");
    }

    pub fn settled(&mut self, run_id: &RunId) {
        if self.run.as_ref() == Some(run_id) {
            self.thinking.clear();
            self.text.clear();
            self.dirty_tools.extend(self.live.keys().cloned());
            self.live.clear();
            self.run = None;
            self.temporary_dirty = true;
        }
    }

    pub fn event(&mut self, event: &ServerEvent, session: &Session, items: &[Item]) {
        if self.session.as_ref() != Some(&event.session_id) || event.event_seq <= self.event {
            return;
        }
        if event.event_seq.value() != self.event.value().saturating_add(1) {
            self.lagged(session, items);
            if event.event_seq <= self.event {
                return;
            }
        }
        self.event = self.event.max(event.event_seq);
        self.sync(session, items);
        let run_id = match &event.payload {
            ServerEventPayload::ItemDelta { run_id, .. }
            | ServerEventPayload::StepRetrying { run_id, .. }
            | ServerEventPayload::ItemStarted { run_id, .. }
            | ServerEventPayload::ItemCompleted { run_id, .. } => run_id,
            ServerEventPayload::RunCompleted { run } => {
                self.settled(&run.id);
                return;
            }
            _ => return,
        };
        if session.active_run_id.as_ref() != Some(run_id) {
            return;
        }
        match &event.payload {
            ServerEventPayload::ItemDelta {
                delta: ItemDelta::TextDelta { text },
                ..
            } if event.record_seq >= session.record_seq => {
                if self.text.len() < 128 * 1024 {
                    self.text.push_str(text);
                }
            }
            ServerEventPayload::ItemDelta {
                delta: ItemDelta::ReasoningDelta { text },
                ..
            } if event.record_seq >= session.record_seq => {
                if self.thinking.len() < 128 * 1024 {
                    self.thinking.push_str(text);
                }
            }
            ServerEventPayload::StepRetrying { attempt, error, .. }
                if event.record_seq >= session.record_seq =>
            {
                self.thinking.clear();
                self.text.clear();
                self.notice(&format!("Model retry {attempt}: {}", error.message));
            }
            ServerEventPayload::ItemDelta {
                item_id,
                delta: ItemDelta::ToolOutputDelta { update },
                ..
            } => {
                let is_active_tool = items.iter().any(|item| {
                    matches!(
                        item,
                        Item::ToolCall { id, status, .. }
                            if id == item_id
                                && matches!(status, ItemStatus::InProgress | ItemStatus::AwaitingApproval)
                    )
                });
                if is_active_tool {
                    let key = ToolKey(item_id.clone());
                    let live = self.live.entry(key.clone()).or_default();
                    live.partial |= self.fragment;
                    live.push(update);
                    self.dirty_tools.insert(key);
                }
            }
            _ => {}
        }
        self.temporary_dirty = true;
    }

    fn reconcile(&mut self, session: &Session, items: &[Item]) {
        let mut specs = Vec::new();
        let mut notices: Vec<_> = self.notices.iter().collect();
        notices.sort_by_key(|notice| notice.after_item.min(items.len()));
        let mut notices = notices.into_iter().peekable();
        for index in 0..=items.len() {
            while let Some(notice) = notices.next_if(|n| n.after_item.min(items.len()) == index) {
                specs.push((
                    BlockKey::Notice(notice.id),
                    Content::Text(notice.text.clone(), Style::default()),
                ));
            }
            let Some(item) = items.get(index) else {
                break;
            };
            match item {
                Item::UserMessage { id, content, .. } => {
                    let text = parts_text(content);
                    specs.push((
                        BlockKey::Item(id.clone()),
                        Content::Text(format!("You: {text}"), Style::default().bold()),
                    ));
                }
                Item::Reasoning {
                    id, text, redacted, ..
                } => {
                    let body = if redacted == &Some(true) {
                        "Thinking: [redacted]".to_owned()
                    } else if let Some(t) = text.as_deref().filter(|t| !t.is_empty()) {
                        format!("Thinking:\n{t}")
                    } else {
                        continue;
                    };
                    specs.push((
                        BlockKey::Item(id.clone()),
                        Content::Text(
                            body,
                            Style::default()
                                .fg(Color::DarkGray)
                                .add_modifier(Modifier::ITALIC),
                        ),
                    ));
                }
                Item::AssistantMessage { id, content, .. } => {
                    let text = parts_text(content);
                    if !text.is_empty() {
                        specs.push((BlockKey::Item(id.clone()), Content::Markdown(text)));
                    }
                }
                Item::ToolCall {
                    id,
                    run_id,
                    status,
                    tool_name,
                    arguments,
                    output,
                    metadata,
                    is_error,
                    ..
                } => {
                    let key = ToolKey(id.clone());
                    let active = matches!(
                        status,
                        ItemStatus::InProgress | ItemStatus::AwaitingApproval
                    ) && run_id
                        .as_ref()
                        .map_or(session.active_run_id.is_some(), |run| {
                            session.active_run_id.as_ref() == Some(run)
                        });
                    specs.push((
                        BlockKey::Tool(key.clone()),
                        Content::Tool(Box::new(ToolBlock {
                            key,
                            run_id: run_id.clone(),
                            status: *status,
                            tool_name: tool_name.clone(),
                            arguments: arguments.clone(),
                            output: output.as_deref().map(parts_text),
                            metadata: metadata.clone(),
                            is_error: is_error.unwrap_or(false),
                            active,
                        })),
                    ));
                }
                Item::Compaction { id, summary, .. } => {
                    specs.push((
                        BlockKey::Item(id.clone()),
                        Content::Text(
                            format!("[compaction] {summary}"),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ));
                }
                Item::Custom { id, kind, .. } => {
                    specs.push((
                        BlockKey::Item(id.clone()),
                        Content::Text(format!("[{kind}]"), Style::default().fg(Color::DarkGray)),
                    ));
                }
                _ => {}
            }
        }
        let mut old: BTreeMap<_, _> = std::mem::take(&mut self.blocks)
            .into_iter()
            .map(|block| (block.key.clone(), block))
            .collect();
        self.blocks = specs
            .into_iter()
            .map(|(key, content)| {
                if let Some(mut block) = old.remove(&key) {
                    if block.content != content {
                        block.content = content;
                        block.dirty = true;
                    }
                    block
                } else {
                    Block {
                        key,
                        content,
                        rows: Vec::new(),
                        sources: Vec::new(),
                        dirty: true,
                        gap: 0,
                    }
                }
            })
            .collect();
        for index in 0..self.blocks.len() {
            self.blocks[index].gap = usize::from(self.blocks.get(index + 1).is_some_and(|next| {
                !matches!(
                    (&self.blocks[index].key, &next.key),
                    (_, BlockKey::Notice(_)) | (BlockKey::Tool(_), BlockKey::Tool(_))
                )
            }));
        }
        let keys: BTreeSet<_> = self
            .blocks
            .iter()
            .filter_map(|block| match &block.content {
                Content::Tool(tool) => Some(tool.key.clone()),
                _ => None,
            })
            .collect();
        self.live.retain(|key, _| {
            self.blocks.iter().any(|block| {
                matches!(
                    &block.content,
                    Content::Tool(tool) if &tool.key == key && tool.output.is_none()
                )
            })
        });
        if self
            .selected
            .as_ref()
            .is_some_and(|key| !keys.contains(key))
        {
            self.selected = None;
        }
    }

    pub fn prepare(&mut self, session: &Session, items: &[Item], width: u16) {
        if width == 0 {
            return;
        }
        let resized = self.width != width;
        let changing = resized
            || self.temporary_dirty
            || self.record != Some(session.record_seq)
            || self.history_dirty
            || !self.dirty_tools.is_empty();
        let reading_anchor = (self.anchor.is_none() && changing)
            .then(|| self.reading_anchor())
            .flatten();
        if self.anchor.is_none()
            && (resized
                || self.record != Some(session.record_seq)
                || self.history_dirty
                || !self.dirty_tools.is_empty())
            && let Some(top) = self.top
            && let Some(index) = self.offsets.iter().rposition(|offset| *offset <= top)
        {
            self.anchor = Some((
                self.blocks[index].key.clone(),
                self.offsets[index] as isize - top as isize,
            ));
        }
        if self.record != Some(session.record_seq) || self.history_dirty {
            self.sync(session, items);
            self.reconcile(session, items);
            self.record = Some(session.record_seq);
            self.history_dirty = false;
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
        } else if resized {
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
        }
        self.offsets.clear();
        self.history_height = 0;
        for block in &mut self.blocks {
            self.offsets.push(self.history_height);
            let tool_dirty =
                matches!(&block.key, BlockKey::Tool(key) if self.dirty_tools.contains(key));
            if block.dirty || resized || tool_dirty {
                block.rows = match &block.content {
                    Content::Text(text, style) => wrap(&sanitize(text), width)
                        .into_iter()
                        .map(|line| line.style(*style))
                        .collect(),
                    Content::Markdown(text) => {
                        let rendered = markdown::render(text, width, "Assistant");
                        block.sources = rendered.sources;
                        rendered.rows
                    }
                    Content::Tool(tool) => tool.render(
                        width,
                        self.detailed || self.expanded.get(&tool.key).copied().unwrap_or(false),
                        self.live.get(&tool.key),
                    ),
                };
                block.dirty = false;
                #[cfg(test)]
                {
                    self.reflows += 1;
                }
            }
            self.history_height += block.rows.len() + block.gap;
        }
        self.dirty_tools.clear();
        if self.browsing && self.selected.is_none() {
            self.selected = self.blocks.iter().find_map(|block| match &block.key {
                BlockKey::Tool(key) => Some(key.clone()),
                _ => None,
            });
        }
        if resized {
            self.temporary_dirty = true;
        }
        self.width = width;
        if self.temporary_dirty {
            self.transient.clear();
            self.transient_sources.clear();
            self.rendered_draft.clone_from(&self.text);
            if !self.thinking.is_empty() {
                if self.history_height > 0 {
                    self.transient.push(Line::default());
                    self.transient_sources.push(0);
                }
                let style = Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC);
                for line in wrap(&sanitize(&format!("Thinking:\n{}", self.thinking)), width) {
                    self.transient.push(line.style(style));
                    self.transient_sources.push(0);
                }
            }
            if !self.text.is_empty() {
                let label = if self.fragment {
                    "Assistant (fragment)"
                } else {
                    "Assistant (streaming)"
                };
                if self.history_height > 0 || !self.transient.is_empty() {
                    self.transient.push(Line::default());
                    self.transient_sources.push(0);
                }
                let rendered = markdown::render(&self.text, width, label);
                self.transient.extend(rendered.rows);
                self.transient_sources.extend(rendered.sources);
            }
            self.temporary_dirty = false;
        }
        if let Some((key, screen_row)) = self.anchor.take()
            && let Some(index) = self.blocks.iter().position(|block| block.key == key)
        {
            let screen_row =
                screen_row.max(-(self.blocks[index].rows.len().saturating_sub(1) as isize));
            self.top = Some((self.offsets[index] as isize - screen_row).max(0) as usize);
        }
        if let Some(anchor) = reading_anchor {
            self.restore_reading_anchor(anchor);
        }
    }

    fn reading_anchor(&self) -> Option<ReadingAnchor> {
        let top = self.top?;
        if top >= self.history_height {
            let source = *self.transient_sources.get(top - self.history_height)?;
            return Some(ReadingAnchor::Draft(source, self.rendered_draft.clone()));
        }
        let index = self
            .offsets
            .partition_point(|offset| *offset <= top)
            .saturating_sub(1);
        let block = self.blocks.get(index)?;
        block
            .sources
            .get(top - self.offsets[index])
            .map(|source| ReadingAnchor::Block(block.key.clone(), *source))
    }

    fn restore_reading_anchor(&mut self, anchor: ReadingAnchor) {
        let (key, source) = match anchor {
            ReadingAnchor::Block(key, source) => (key, source),
            ReadingAnchor::Draft(source, text) => {
                if !text.is_empty() && self.text.starts_with(&text) {
                    self.top = Some(self.history_height + row_at(&self.transient_sources, source));
                    return;
                }
                let Some(block) = self.blocks.iter().rev().find(|block| {
                    matches!(&block.content, Content::Markdown(body) if !text.is_empty() && body.starts_with(&text))
                }) else {
                    return;
                };
                (block.key.clone(), source)
            }
        };
        if let Some(index) = self.blocks.iter().position(|block| block.key == key) {
            self.top = Some(self.offsets[index] + row_at(&self.blocks[index].sources, source));
        }
    }

    pub fn viewport(&mut self, area: Rect) {
        self.viewport = area;
    }

    pub fn contains(&self, column: u16, row: u16) -> bool {
        column >= self.viewport.x
            && column < self.viewport.x.saturating_add(self.viewport.width)
            && row >= self.viewport.y
            && row < self.viewport.y.saturating_add(self.viewport.height)
    }

    pub fn browsing(&self) -> bool {
        self.browsing
    }

    pub fn detailed(&self) -> bool {
        self.detailed
    }

    pub fn action(&self, event: &Event) -> Option<Action> {
        if !self.browsing {
            return None;
        }
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => Some(Action::None),
            Event::Key(key)
                if key.code == KeyCode::F(6)
                    || key.code == KeyCode::Tab
                    || key.code == KeyCode::PageUp
                    || key.code == KeyCode::PageDown
                    || (key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c' | 'n' | 'd' | 'o'))) =>
            {
                None
            }
            Event::Key(key) => match key.code {
                KeyCode::Up => Some(Action::SelectTool(-1)),
                KeyCode::Down => Some(Action::SelectTool(1)),
                KeyCode::Enter => Some(Action::ToggleTool),
                KeyCode::Esc => Some(Action::LeaveBrowse),
                _ => Some(Action::None),
            },
            Event::Paste(_) => Some(Action::None),
            _ => None,
        }
    }

    pub fn toggle_browse(&mut self) {
        self.browsing = !self.browsing;
        if self.browsing && self.selected.is_none() {
            self.selected = self
                .blocks
                .iter()
                .zip(&self.offsets)
                .find_map(|(block, offset)| match &block.key {
                    BlockKey::Tool(key) if *offset >= self.visible_top => Some(key.clone()),
                    _ => None,
                })
                .or_else(|| {
                    self.blocks.iter().rev().find_map(|block| match &block.key {
                        BlockKey::Tool(key) => Some(key.clone()),
                        _ => None,
                    })
                });
        }
        if self.browsing {
            self.reveal_selected();
        }
    }

    pub fn leave_browse(&mut self) {
        self.browsing = false;
    }

    pub fn select_tool(&mut self, direction: i16) {
        let keys: Vec<_> = self
            .blocks
            .iter()
            .filter_map(|block| match &block.key {
                BlockKey::Tool(key) => Some(key.clone()),
                _ => None,
            })
            .collect();
        if keys.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|key| keys.iter().position(|candidate| candidate == key))
            .unwrap_or(keys.len() - 1);
        let next = current
            .saturating_add_signed(isize::from(direction))
            .min(keys.len() - 1);
        self.selected = Some(keys[next].clone());
        self.reveal_selected();
    }

    fn reveal_selected(&mut self) {
        if let Some(index) = self.blocks.iter().position(|block| {
            matches!(&block.key, BlockKey::Tool(key) if Some(key) == self.selected.as_ref())
        }) {
            let row = self.offsets[index];
            if row < self.visible_top || row >= self.visible_top + self.height {
                self.top = Some(row);
            }
        }
    }

    pub fn toggle_selected(&mut self) {
        if let Some(key) = self.selected.clone() {
            if let Some(index) = self
                .blocks
                .iter()
                .position(|block| block.key == BlockKey::Tool(key.clone()))
            {
                self.anchor = Some((
                    self.blocks[index].key.clone(),
                    self.offsets[index] as isize - self.visible_top as isize,
                ));
            }
            let was_expanded = self.detailed || self.expanded.get(&key).copied().unwrap_or(false);
            // A local toggle returns from detailed mode without discarding other disclosures.
            if self.detailed {
                self.toggle_details();
            }
            self.expanded.insert(key.clone(), !was_expanded);
            self.dirty_tools.insert(key);
        }
    }

    pub fn click(&mut self, column: u16, row: u16) {
        if !self.viewport.contains((column, row).into()) {
            self.leave_browse();
            return;
        }
        let absolute = self.visible_top + usize::from(row - self.viewport.y);
        if let Some(index) = self.offsets.iter().position(|offset| *offset == absolute)
            && let BlockKey::Tool(key) = &self.blocks[index].key
        {
            self.selected = Some(key.clone());
            self.browsing = true;
            self.toggle_selected();
        }
    }

    pub fn toggle_details(&mut self) {
        if self.anchor.is_none()
            && let Some(index) = self
                .offsets
                .iter()
                .rposition(|offset| *offset <= self.visible_top)
        {
            self.anchor = Some((
                self.blocks[index].key.clone(),
                self.offsets[index] as isize - self.visible_top as isize,
            ));
        }
        self.detailed = !self.detailed;
        for block in &mut self.blocks {
            if matches!(block.content, Content::Tool(_)) {
                block.dirty = true;
            }
        }
    }

    pub fn scroll(&mut self, up: bool) {
        let page = self.height.saturating_sub(1).max(1);
        let bottom = self.len().saturating_sub(self.height);
        let top = self.top.unwrap_or(bottom);
        self.top = if up {
            Some(top.saturating_sub(page))
        } else {
            let next = top.saturating_add(page);
            (next < bottom).then_some(next)
        };
    }

    pub fn scroll_lines(&mut self, rows: i16) {
        let bottom = self.len().saturating_sub(self.height);
        let top = self.top.unwrap_or(bottom).min(bottom);
        let distance = usize::from(rows.unsigned_abs());
        let next = if rows < 0 {
            top.saturating_sub(distance)
        } else {
            top.saturating_add(distance)
        };
        self.top = (next < bottom).then_some(next);
    }

    fn len(&self) -> usize {
        self.history_height + self.transient.len()
    }

    pub fn window(&mut self, height: u16) -> Vec<Line<'static>> {
        self.height = usize::from(height);
        let bottom = self.len().saturating_sub(self.height);
        self.visible_top = self.top.unwrap_or(bottom).min(bottom);
        let start = self.visible_top;
        let end = (start + self.height).min(self.len());
        let mut rows = Vec::with_capacity(end - start);
        // Skip offscreen blocks and clone only visible rows from their wrapping caches.
        let first = self
            .offsets
            .partition_point(|offset| *offset <= start)
            .saturating_sub(1);
        for (index, block) in self.blocks.iter().enumerate().skip(first) {
            let offset = self.offsets[index];
            if offset >= end {
                break;
            }
            for row in start.saturating_sub(offset)..(end - offset).min(block.rows.len()) {
                let mut line = block.rows[row].clone();
                if self.browsing
                    && row == 0
                    && matches!(&block.key, BlockKey::Tool(key) if Some(key) == self.selected.as_ref())
                {
                    line.style = line
                        .style
                        .patch(Style::default().bg(Color::DarkGray).bold());
                }
                rows.push(line);
            }
            let separator = offset + block.rows.len();
            if block.gap > 0 && separator >= start && separator < end {
                rows.push(Line::default());
            }
        }
        if end > self.history_height {
            rows.extend(
                self.transient
                    [start.saturating_sub(self.history_height)..end - self.history_height]
                    .iter()
                    .cloned(),
            );
        }
        rows
    }

    pub fn position(&self) -> (usize, usize) {
        (self.len().saturating_sub(self.height), self.visible_top)
    }
}

/// Count display rows before rendering, so even a single enormous JSON line has a
/// bounded collapsed preview. Hidden rows never allocate terminal buffers.
pub(super) fn preview(
    text: &str,
    width: u16,
    limit: usize,
    tail: bool,
) -> (Vec<Line<'static>>, usize) {
    if limit == usize::MAX {
        return (wrap(text, width), 0);
    }
    let mut paragraphs = Vec::new();
    for logical in text.split('\n') {
        let paragraph = Paragraph::new(logical).wrap(Wrap { trim: false });
        let count = paragraph.line_count(width).max(1);
        if count > usize::from(u16::MAX) {
            // Match wrap's chunk boundaries without allocating the hidden rows.
            let mut start = 0;
            for (offset, _) in logical.char_indices().skip(1).step_by(16_384) {
                if offset > start {
                    let chunk = Paragraph::new(&logical[start..offset]).wrap(Wrap { trim: false });
                    let count = chunk.line_count(width).max(1);
                    paragraphs.push((chunk, count));
                    start = offset;
                }
            }
            let chunk = Paragraph::new(&logical[start..]).wrap(Wrap { trim: false });
            let count = chunk.line_count(width).max(1);
            paragraphs.push((chunk, count));
        } else {
            paragraphs.push((paragraph, count));
        }
    }
    let total: usize = paragraphs.iter().map(|(_, count)| count).sum();
    let shown = limit.min(total);
    let start = if tail { total - shown } else { 0 };
    let end = start + shown;
    let mut offset = 0;
    let mut rows = Vec::with_capacity(shown);
    for (paragraph, count) in paragraphs {
        if offset >= end {
            break;
        }
        let from = start.saturating_sub(offset);
        let to = end.saturating_sub(offset).min(count);
        if from < to {
            for row in from..to {
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                paragraph
                    .clone()
                    .scroll((row as u16, 0))
                    .render(area, &mut buffer);
                rows.push(buffer_line(&buffer, width, 0));
            }
        }
        offset += count;
    }
    (rows, total - shown)
}

fn buffer_line(buffer: &Buffer, width: u16, y: u16) -> Line<'static> {
    let mut row = String::new();
    let mut x = 0;
    while x < width {
        let symbol = buffer[(x, y)].symbol();
        row.push_str(symbol);
        x = x.saturating_add(Span::raw(symbol).width().max(1) as u16);
    }
    Line::from(row.trim_end().to_owned())
}

pub(super) fn wrap(text: &str, width: u16) -> Vec<Line<'static>> {
    // Ratatui owns grapheme widths and wrapping. Cache its rendered rows so later
    // frames never traverse or reflow the complete conversation.
    let mut rows = Vec::new();
    for logical in text.split('\n') {
        let paragraph = Paragraph::new(logical).wrap(Wrap { trim: false });
        let count = paragraph.line_count(width).max(1);
        // A logical line longer than this cannot be scrolled with Paragraph's u16
        // offset. Split at Unicode scalar boundaries before handing it to widgets.
        if count > usize::from(u16::MAX) {
            let mut start = 0;
            for (offset, _) in logical.char_indices().skip(1).step_by(16_384) {
                if offset > start {
                    rows.extend(wrap(&logical[start..offset], width));
                    start = offset;
                }
            }
            rows.extend(wrap(&logical[start..], width));
            continue;
        }
        for offset in (0..count).step_by(128) {
            let height = (count - offset).min(128) as u16;
            let area = Rect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            paragraph
                .clone()
                .scroll((offset as u16, 0))
                .render(area, &mut buffer);
            for y in 0..height {
                rows.push(buffer_line(&buffer, width, y));
            }
        }
    }
    rows
}

#[cfg(test)]
pub(super) fn fixture_session() -> Session {
    serde_json::from_value(serde_json::json!({
        "id": "ses_test",
        "cwd": "/workspace",
        "loaded": true,
        "status": "busy",
        "model": {"id": "fixture", "provider": "local"},
        "activeRunId": "run_000001",
        "recordSeq": "1",
        "eventSeq": "0",
        "usage": {},
        "metadata": {},
        "createdAt": "2026-12-15T10:00:00.000Z",
        "updatedAt": "2026-12-15T10:00:00.000Z"
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_protocol::{
        ApiErrorBody, ContentPart, ErrorType, InputDelivery, MessagePhase, Timestamp, ToolOrigin,
    };
    use serde_json::json;
    use std::time::Instant;

    fn ts() -> Timestamp {
        Timestamp::parse("2026-12-15T10:00:00.000Z").unwrap()
    }

    fn delta(sequence: u64, record: u64, run: &str, text: &str) -> ServerEvent {
        ServerEvent::new(
            format!("evt_{sequence}"),
            ts(),
            SessionId::try_new("ses_test").unwrap(),
            Sequence::new(sequence),
            Sequence::new(record),
            ServerEventPayload::ItemDelta {
                run_id: RunId::try_new(run).unwrap(),
                step_index: 1,
                item_id: ItemId::try_new("itm_000099").unwrap(),
                delta: ItemDelta::TextDelta {
                    text: text.to_owned(),
                },
            },
        )
    }

    fn user_item(id: &str, text: &str) -> Item {
        Item::UserMessage {
            id: ItemId::try_new(id).unwrap(),
            session_id: SessionId::try_new("ses_test").unwrap(),
            run_id: Some(RunId::try_new("run_000001").unwrap()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            delivery: InputDelivery::Prompt,
            content: vec![ContentPart::text(text)],
            created_at: ts(),
        }
    }

    fn assistant_item(id: &str, text: &str) -> Item {
        Item::AssistantMessage {
            id: ItemId::try_new(id).unwrap(),
            session_id: SessionId::try_new("ses_test").unwrap(),
            run_id: Some(RunId::try_new("run_000001").unwrap()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            phase: MessagePhase::Final,
            content: vec![ContentPart::text(text)],
            created_at: ts(),
        }
    }

    fn tool_item(
        id: &str,
        call_id: &str,
        name: &str,
        args: serde_json::Value,
        status: ItemStatus,
        output: Option<&str>,
        is_error: Option<bool>,
    ) -> Item {
        Item::ToolCall {
            id: ItemId::try_new(id).unwrap(),
            session_id: SessionId::try_new("ses_test").unwrap(),
            run_id: Some(RunId::try_new("run_000001").unwrap()),
            step_index: Some(1),
            status,
            call_id: call_id.into(),
            tool_name: name.into(),
            origin: ToolOrigin::Builtin,
            arguments: args.as_object().unwrap().clone(),
            output: output.map(|o| vec![ContentPart::text(o)]),
            artifact_id: None,
            metadata: None,
            is_error,
            approval_id: None,
            approval_outcome: None,
            created_at: ts(),
        }
    }

    fn progress(
        sequence: u64,
        record: u64,
        item_id: &str,
        stream: &str,
        text: &str,
    ) -> ServerEvent {
        ServerEvent::new(
            format!("evt_{sequence}"),
            ts(),
            SessionId::try_new("ses_test").unwrap(),
            Sequence::new(sequence),
            Sequence::new(record),
            ServerEventPayload::ItemDelta {
                run_id: RunId::try_new("run_000001").unwrap(),
                step_index: 1,
                item_id: ItemId::try_new(item_id).unwrap(),
                delta: ItemDelta::ToolOutputDelta {
                    update: json!({"stream": stream, "text": text}),
                },
            },
        )
    }

    fn output(
        transcript: &mut Transcript,
        session: &Session,
        items: &[Item],
        width: u16,
    ) -> String {
        transcript.prepare(session, items, width);
        transcript
            .window(u16::MAX)
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.as_ref()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn disclosures_survive_resize_resync_and_detail_mode_without_reusing_item_ids() {
        let mut session = fixture_session();
        let mut items = vec![
            tool_item(
                "itm_000001",
                "same",
                "read",
                json!({"path":"first.rs"}),
                ItemStatus::Completed,
                Some("FIRST_BODY"),
                Some(false),
            ),
            tool_item(
                "itm_000002",
                "same",
                "read",
                json!({"path":"second.rs"}),
                ItemStatus::Completed,
                Some("SECOND_BODY"),
                Some(false),
            ),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        transcript.prepare(&session, &items, 80);
        transcript.window(20);
        transcript.toggle_browse();
        transcript.toggle_selected();
        let text = output(&mut transcript, &session, &items, 80);
        assert!(text.contains("FIRST_BODY"));
        assert!(!text.contains("SECOND_BODY"));
        let reflows = transcript.reflows;
        transcript.prepare(&session, &items, 80);
        assert_eq!(
            transcript.reflows, reflows,
            "unchanged frames reuse block caches"
        );
        transcript.toggle_details();
        let text = output(&mut transcript, &session, &items, 80);
        assert!(text.contains("FIRST_BODY") && text.contains("SECOND_BODY"));
        transcript.toggle_details();
        transcript.baseline(&session, &items);
        let text = output(&mut transcript, &session, &items, 35);
        assert!(text.contains("FIRST_BODY"));
        assert!(!text.contains("SECOND_BODY"));
        items = vec![tool_item(
            "itm_000005",
            "same",
            "read",
            json!({"path":"branch.rs"}),
            ItemStatus::Completed,
            Some("BRANCH_BODY"),
            Some(false),
        )];
        session.record_seq = session.record_seq.next();
        let text = output(&mut transcript, &session, &items, 80);
        assert!(
            !text.contains("BRANCH_BODY"),
            "a different declaring item starts collapsed"
        );
    }

    #[test]
    fn parallel_live_output_accumulates_across_commits_and_settles_in_call_order() {
        let mut session = fixture_session();
        let mut items = vec![
            user_item("itm_000001", "QUESTION"),
            tool_item(
                "itm_000002",
                "z",
                "bash",
                json!({"command":"FIRST_COMMAND"}),
                ItemStatus::InProgress,
                None,
                None,
            ),
            tool_item(
                "itm_000003",
                "a",
                "bash",
                json!({"command":"SECOND_COMMAND"}),
                ItemStatus::InProgress,
                None,
                None,
            ),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        transcript.toggle_details();
        transcript.prepare(&session, &items, 80);
        let reflows = transcript.reflows;
        transcript.event(
            &progress(1, 1, "itm_000003", "stdout", "part"),
            &session,
            &items,
        );
        transcript.prepare(&session, &items, 80);
        assert_eq!(
            transcript.reflows,
            reflows + 1,
            "only the changed tool reflows"
        );
        session.record_seq = Sequence::new(2);
        transcript.sync(&session, &items);
        transcript.event(
            &progress(2, 1, "itm_000003", "stdout", "-two\n"),
            &session,
            &items,
        );
        transcript.event(
            &progress(3, 2, "itm_000002", "stderr", "first error\n"),
            &session,
            &items,
        );
        let text = output(&mut transcript, &session, &items, 80);
        assert!(text.contains("part-two"));
        assert!(text.find("FIRST_COMMAND") < text.find("SECOND_COMMAND"));
        items[1] = tool_item(
            "itm_000002",
            "z",
            "bash",
            json!({"command":"FIRST_COMMAND"}),
            ItemStatus::Failed,
            Some("FIRST_FINAL"),
            Some(true),
        );
        session.record_seq = Sequence::new(3);
        let text = output(&mut transcript, &session, &items, 80);
        assert!(text.contains("FIRST_FINAL"));
        assert!(text.contains("part-two"));
        assert!(!text.contains("first error"));
        items[2] = tool_item(
            "itm_000003",
            "a",
            "bash",
            json!({"command":"SECOND_COMMAND"}),
            ItemStatus::Completed,
            Some("SECOND_FINAL"),
            Some(false),
        );
        session.record_seq = Sequence::new(4);
        let text = output(&mut transcript, &session, &items, 80);
        assert!(text.find("FIRST_FINAL") < text.find("SECOND_FINAL"));
        assert!(!text.contains("part-two"));
    }

    #[test]
    fn reasoning_deltas_and_committed_reasoning_items_render() {
        let mut session = fixture_session();
        let mut items = Vec::new();
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        let reasoning_evt = ServerEvent::new(
            "evt_1",
            ts(),
            SessionId::try_new("ses_test").unwrap(),
            Sequence::new(1),
            Sequence::new(1),
            ServerEventPayload::ItemDelta {
                run_id: RunId::try_new("run_000001").unwrap(),
                step_index: 1,
                item_id: ItemId::try_new("itm_000001").unwrap(),
                delta: ItemDelta::ReasoningDelta {
                    text: "checking constraints".into(),
                },
            },
        );
        transcript.event(&reasoning_evt, &session, &items);
        let streamed = output(&mut transcript, &session, &items, 80);
        assert!(streamed.contains("Thinking:"));
        assert!(streamed.contains("checking constraints"));

        items.push(Item::Reasoning {
            id: ItemId::try_new("itm_000001").unwrap(),
            session_id: SessionId::try_new("ses_test").unwrap(),
            run_id: Some(RunId::try_new("run_000001").unwrap()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            summary: None,
            text: Some("checking constraints".into()),
            redacted: Some(false),
            created_at: ts(),
        });
        session.record_seq = Sequence::new(2);
        session.active_run_id = None;
        let committed = output(&mut transcript, &session, &items, 80);
        assert!(committed.contains("checking constraints"));
    }

    #[test]
    fn mouse_disclosure_keeps_header_at_its_viewport_row_and_ignores_other_areas() {
        let session = fixture_session();
        let items = vec![
            user_item("itm_000001", "before\nmore context"),
            tool_item(
                "itm_000002",
                "call",
                "read",
                json!({"path":"file.rs"}),
                ItemStatus::Completed,
                Some(
                    &(0..40)
                        .map(|i| format!("body {i}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Some(false),
            ),
            assistant_item("itm_000003", &"following\n".repeat(40)),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        transcript.prepare(&session, &items, 76);
        transcript.viewport(Rect::new(2, 3, 76, 10));
        transcript.top = Some(1);
        transcript.window(10);
        let index = transcript
            .blocks
            .iter()
            .position(|block| matches!(block.key, BlockKey::Tool(_)))
            .unwrap();
        let header_row = transcript.offsets[index] - transcript.visible_top;
        transcript.click(0, 3 + header_row as u16);
        assert!(transcript.expanded.is_empty());
        transcript.click(3, 3 + header_row as u16);
        assert!(transcript.browsing());
        transcript.prepare(&session, &items, 76);
        transcript.window(10);
        assert_eq!(
            transcript.offsets[index] - transcript.visible_top,
            header_row
        );
        assert!(transcript.blocks[index].rows.iter().any(|line| {
            line.spans
                .iter()
                .any(|span| span.content.contains("body 0"))
        }));
        transcript.click(3, 3 + header_row as u16);
        transcript.prepare(&session, &items, 76);
        transcript.window(10);
        assert_eq!(
            transcript.offsets[index] - transcript.visible_top,
            header_row
        );
        assert_eq!(transcript.blocks[index].rows.len(), 1);
        transcript.click(0, 0);
        assert!(!transcript.browsing());
    }

    #[test]
    fn visual_previews_match_unicode_wrapping_and_bound_long_json_lines() {
        let text = "你好 e\u{301} 👨‍👩‍👧‍👦\n\nabcdefghi\nlast😀";
        for width in [4, 9, 32] {
            let full = wrap(text, width);
            for limit in [0, 3, 5] {
                let (head, hidden) = preview(text, width, limit, false);
                let shown = limit.min(full.len());
                assert_eq!(head, full[..shown]);
                assert_eq!(hidden, full.len() - shown);
                let (tail, hidden) = preview(text, width, limit, true);
                assert_eq!(tail, full[hidden..]);
            }
        }
        let json = format!("{{\"data\":\"{}\"}}", "界".repeat(20_000));
        let (rows, hidden) = preview(&json, 32, 3, false);
        assert_eq!(rows.len(), 3);
        assert!(hidden > 1_000);
        assert!(rows.iter().all(|row| row.width() <= 32));
        let (rows, hidden) = preview(&format!("{}END", "x".repeat(131_100)), 1, 5, true);
        assert!(hidden > usize::from(u16::MAX));
        assert_eq!(rows, ["x", "x", "E", "N", "D"].map(Line::from));
    }

    #[test]
    fn events_reconcile_commits_retries_gaps_and_session_run_identity() {
        let mut session = fixture_session();
        let items = Vec::new();
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        assert!(transcript.fragment);
        transcript.prepare(&session, &items, 30);
        transcript.event(&delta(1, 1, "run_000001", "first"), &session, &items);
        session.event_seq = Some(Sequence::new(2));
        transcript.sync(&session, &items);
        transcript.event(&delta(2, 1, "run_000001", " second"), &session, &items);
        assert_eq!(transcript.text, "first second");
        let mut foreign = delta(3, 1, "run_000001", "foreign");
        foreign.session_id = SessionId::try_new("ses_other").unwrap();
        transcript.event(&foreign, &session, &items);
        transcript.event(&delta(3, 1, "run_000002", "stale run"), &session, &items);
        assert_eq!(transcript.text, "first second");
        session.record_seq = Sequence::new(2);
        transcript.sync(&session, &items);
        transcript.event(
            &delta(4, 1, "run_000001", "late committed text"),
            &session,
            &items,
        );
        assert!(transcript.text.is_empty());
        transcript.event(&delta(5, 2, "run_000001", "new"), &session, &items);
        let retry = ServerEvent::new(
            "evt_6",
            ts(),
            SessionId::try_new("ses_test").unwrap(),
            Sequence::new(6),
            Sequence::new(2),
            ServerEventPayload::StepRetrying {
                run_id: RunId::try_new("run_000001").unwrap(),
                step_index: 1,
                attempt: 1,
                error: ApiErrorBody::custom(ErrorType::ServerError, "retry", "retry", true),
            },
        );
        transcript.event(&retry, &session, &items);
        assert!(transcript.text.is_empty());
        transcript.event(&delta(8, 2, "run_000001", "fragment"), &session, &items);
        assert_eq!(transcript.text, "fragment");
        assert!(transcript.fragment);
        session.active_run_id = None;
        transcript.sync(&session, &items);
        transcript.event(&delta(9, 2, "run_000001", "late"), &session, &items);
        assert!(transcript.text.is_empty());
    }

    #[test]
    fn cached_history_is_reused_during_dense_updates_and_scrolling_stays_anchored() {
        let session = fixture_session();
        let items: Vec<_> = (1..=2_000)
            .map(|i| user_item(&format!("itm_{i:06}"), "A long history row 你好 é 👨‍👩‍👧‍👦"))
            .collect();
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        let start = Instant::now();
        transcript.prepare(&session, &items, 60);
        let initial = start.elapsed();
        transcript.window(20);
        transcript.scroll(true);
        let anchored = transcript.top;
        let start = Instant::now();
        for sequence in 1..=1_000 {
            transcript.event(&delta(sequence, 1, "run_000001", "x"), &session, &items);
            transcript.prepare(&session, &items, 60);
            assert_eq!(transcript.window(20).len(), 20);
        }
        assert_eq!(transcript.rebuilds, 1);
        assert_eq!(transcript.top, anchored);
        eprintln!(
            "2000 items: initial wrap {initial:?}; 1000 deltas {:?}; rebuilds {}",
            start.elapsed(),
            transcript.rebuilds
        );
        transcript.prepare(&session, &items, 30);
        assert_eq!(transcript.rebuilds, 2);
        for _ in 0..1_000 {
            transcript.scroll(false);
        }
        assert_eq!(transcript.top, None);
    }

    #[test]
    fn assistant_markdown_streams_and_commits_with_the_same_styled_body() {
        let body = "# 标题\n\n**bold** `inline`\n\n```rust\n\tlet x = 1;\n```";
        let mut session = fixture_session();
        let mut items = vec![user_item("itm_000001", "**keep user source**")];
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &items);
        transcript.event(&delta(1, 1, "run_000001", body), &session, &items);
        transcript.prepare(&session, &items, 40);
        let draft = transcript.transient.clone();
        let reflows = transcript.reflows;
        transcript.prepare(&session, &items, 40);
        assert_eq!(transcript.reflows, reflows);
        items.push(assistant_item("itm_000002", body));
        session.record_seq = session.record_seq.next();
        session.active_run_id = None;
        transcript.prepare(&session, &items, 40);
        let committed = transcript.blocks[1].rows.clone();
        assert_eq!(&draft[2..], &committed[1..]);
        assert!(transcript.transient.is_empty());
        assert!(output(&mut transcript, &session, &items, 40).contains("**keep user source**"));
    }

    #[test]
    fn widget_wrapping_preserves_unicode_and_removes_terminal_controls() {
        let lines = wrap(&sanitize("你好abc\ne\u{301} 😀\x1b[2J"), 4);
        assert_eq!(lines[0], Line::from("你好"));
        assert!(lines.iter().all(|line| line.width() <= 4));
        let text = lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains("e\u{301}"));
        assert!(text.contains('😀'));
        assert!(!text.contains('\x1b'));
    }
}
