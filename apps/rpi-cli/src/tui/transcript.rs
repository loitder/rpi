use super::{
    input::Action,
    markdown::{self, row_at},
    tool_block::{LiveOutput, Source, ToolBlock, ToolKey},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget, Wrap},
};
use rpi_agent::AgentMessage;
use rpi_ai::{AssistantContent, Message, UserContent};
use rpi_harness::{RuntimeEvent, SessionView};
use rpi_protocol::{DisplayEvent, RunId, SessionId};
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
    // Local command output belongs between the messages observed at arrival.
    after_message: usize,
    text: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum BlockKey {
    Text(Source, usize),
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
    record: Option<u64>,
    observed_record: Option<u64>,
    event: u64,
    width: u16,
    message_count: usize,
    history_dirty: bool,
    blocks: Vec<Block>,
    offsets: Vec<usize>,
    history_height: usize,
    transient: Vec<Line<'static>>,
    transient_sources: Vec<usize>,
    rendered_draft: String,
    temporary_dirty: bool,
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
        !self.text.is_empty() || !self.live.is_empty() || !self.notices.is_empty()
    }

    pub fn baseline(&mut self, snapshot: &SessionView) {
        self.session = Some(snapshot.session_id.clone());
        self.event = snapshot.event_seq;
        self.text.clear();
        self.dirty_tools.extend(self.live.keys().cloned());
        self.live.clear();
        self.temporary_dirty = true;
        self.sync(snapshot);
        self.fragment = snapshot.active_run.is_some();
    }

    pub fn sync(&mut self, snapshot: &SessionView) {
        if self.observed_record != Some(snapshot.record_seq) || self.run != snapshot.active_run {
            self.text.clear();
            self.fragment = false;
            self.temporary_dirty = true;
        }
        if self.run != snapshot.active_run {
            self.dirty_tools.extend(self.live.keys().cloned());
            self.live.clear();
        }
        self.observed_record = Some(snapshot.record_seq);
        self.run = snapshot.active_run;
        self.message_count = snapshot.messages.len();
        // Watch publishes deltas too; leave pending broadcast events consumable.
    }

    pub fn notice(&mut self, text: &str) {
        self.notice_seq += 1;
        self.notices.push(Notice {
            id: self.notice_seq,
            after_message: self.message_count,
            text: sanitize(text),
        });
        if self.notices.len() > 200 {
            self.notices.remove(0);
        }
        self.history_dirty = true;
    }

    pub fn lagged(&mut self, snapshot: &SessionView) {
        self.baseline(snapshot);
        self.fragment = true;
        self.notice("Display updates skipped; committed history synchronized. Following draft is a fragment.");
    }

    pub fn settled(&mut self, run_id: RunId) {
        if self.run == Some(run_id) {
            self.text.clear();
            self.dirty_tools.extend(self.live.keys().cloned());
            self.live.clear();
            self.run = None;
            self.temporary_dirty = true;
        }
    }

    pub fn event(&mut self, event: &RuntimeEvent, snapshot: &SessionView) {
        if self.session.as_ref() != Some(&event.session_id) || event.event_seq <= self.event {
            return;
        }
        if event.event_seq != self.event + 1 {
            self.lagged(snapshot);
            if event.event_seq <= self.event {
                return;
            }
        }
        self.event = self.event.max(event.event_seq);
        self.sync(snapshot);
        let run_id = match &event.event {
            DisplayEvent::TextDelta { run_id, .. }
            | DisplayEvent::ModelRetry { run_id, .. }
            | DisplayEvent::ToolPreparing { run_id, .. }
            | DisplayEvent::ToolProgress { run_id, .. }
            | DisplayEvent::ToolSettled { run_id, .. }
            | DisplayEvent::RunStarted { run_id } => *run_id,
            DisplayEvent::RunSettled(result) => {
                self.settled(result.run_id);
                return;
            }
            _ => return,
        };
        if snapshot.active_run != Some(run_id) {
            return;
        }
        match &event.event {
            DisplayEvent::TextDelta { text, .. } if event.record_seq >= snapshot.record_seq => {
                if self.text.len() < 128 * 1024 {
                    self.text.push_str(text);
                }
            }
            DisplayEvent::ModelRetry { retry, reason, .. }
                if event.record_seq >= snapshot.record_seq =>
            {
                self.text.clear();
                self.notice(&format!("Model retry {retry}: {reason}"));
            }
            DisplayEvent::ToolProgress {
                call_id, update, ..
            } => {
                if let Some(key) = pending_key(snapshot, call_id, run_id, event.record_seq) {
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

    fn reconcile(&mut self, snapshot: &SessionView) {
        let mut specs = Vec::new();
        let mut pending = BTreeMap::new();
        let mut positions = BTreeMap::new();
        let executions: BTreeMap<_, _> = snapshot
            .tool_executions
            .iter()
            .map(|tool| ((Source::Entry(tool.entry_id), tool.call_id.as_str()), tool))
            .collect();
        let mut notices: Vec<_> = self.notices.iter().collect();
        notices.sort_by_key(|notice| notice.after_message.min(snapshot.messages.len()));
        let mut notices = notices.into_iter().peekable();
        for index in 0..=snapshot.messages.len() {
            while let Some(notice) =
                notices.next_if(|n| n.after_message.min(snapshot.messages.len()) == index)
            {
                specs.push((
                    BlockKey::Notice(notice.id),
                    Content::Text(notice.text.clone(), Style::default()),
                ));
            }
            let Some(message) = snapshot.messages.get(index) else {
                break;
            };
            let source = source(snapshot, index);
            match message {
                AgentMessage::Model(Message::User(message)) => {
                    let text = message
                        .content
                        .iter()
                        .filter_map(|part| match part {
                            UserContent::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    specs.push((
                        BlockKey::Text(source, 0),
                        Content::Text(format!("You: {text}"), Style::default().bold()),
                    ));
                }
                AgentMessage::Model(Message::Assistant(message)) => {
                    for (part_index, part) in message.content.iter().enumerate() {
                        match part {
                            AssistantContent::Text(text) if !text.is_empty() => {
                                specs.push((
                                    BlockKey::Text(source, part_index),
                                    Content::Markdown(text.clone()),
                                ));
                            }
                            AssistantContent::ToolCall(call) => {
                                let key = ToolKey {
                                    source,
                                    call_id: call.id.clone(),
                                };
                                let meta = executions.get(&(source, call.id.as_str()));
                                pending.insert(call.id.clone(), key.clone());
                                positions.insert(key.clone(), specs.len());
                                specs.push((
                                    BlockKey::Tool(key.clone()),
                                    Content::Tool(Box::new(ToolBlock {
                                        key,
                                        run_id: meta.map(|m| m.run_id),
                                        call: call.clone(),
                                        result: meta.and_then(|m| m.result.clone()),
                                        details: meta.and_then(|m| m.details.clone()),
                                        started: meta.is_some_and(|m| m.started),
                                        active: snapshot.active_run.is_some(),
                                    })),
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                AgentMessage::Model(Message::ToolResult(result)) => {
                    if let Some(key) = pending.remove(&result.tool_call_id) {
                        if let Content::Tool(tool) = &mut specs[positions[&key]].1 {
                            tool.result = Some(result.clone());
                        }
                    } else {
                        let key = ToolKey {
                            source,
                            call_id: result.tool_call_id.clone(),
                        };
                        specs.push((
                            BlockKey::Tool(key.clone()),
                            Content::Tool(Box::new(ToolBlock {
                                key,
                                run_id: None,
                                call: rpi_ai::ToolCall {
                                    id: result.tool_call_id.clone(),
                                    name: "tool".into(),
                                    arguments: serde_json::Map::new(),
                                },
                                result: Some(result.clone()),
                                details: None,
                                started: false,
                                active: false,
                            })),
                        ));
                    }
                }
                AgentMessage::Custom { kind, .. } => {
                    specs.push((
                        BlockKey::Text(source, 0),
                        Content::Text(format!("[{kind}]"), Style::default().fg(Color::DarkGray)),
                    ));
                }
                _ => {}
            }
        }
        for (_, content) in &mut specs {
            if let Content::Tool(tool) = content {
                tool.active = tool.result.is_none()
                    && tool.run_id.map_or(snapshot.active_run.is_some(), |run| {
                        snapshot.active_run == Some(run)
                    });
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
        self.live.retain(|key, _| self.blocks.iter().any(|block| matches!(&block.content, Content::Tool(tool) if &tool.key == key && tool.result.is_none())));
        if self
            .selected
            .as_ref()
            .is_some_and(|key| !keys.contains(key))
        {
            self.selected = None;
        }
    }

    pub fn prepare(&mut self, snapshot: &SessionView, width: u16) {
        if width == 0 {
            return;
        }
        let resized = self.width != width;
        let changing = resized
            || self.temporary_dirty
            || self.record != Some(snapshot.record_seq)
            || self.history_dirty
            || !self.dirty_tools.is_empty();
        let reading_anchor = (self.anchor.is_none() && changing)
            .then(|| self.reading_anchor())
            .flatten();
        if self.anchor.is_none()
            && (resized
                || self.record != Some(snapshot.record_seq)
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
        if self.record != Some(snapshot.record_seq) || self.history_dirty {
            self.sync(snapshot);
            self.reconcile(snapshot);
            self.record = Some(snapshot.record_seq);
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
            if !self.text.is_empty() {
                let label = if self.fragment {
                    "Assistant (fragment)"
                } else {
                    "Assistant (streaming)"
                };
                if self.history_height > 0 {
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
        if let Some(index) = self.blocks.iter().position(|block| matches!(&block.key, BlockKey::Tool(key) if Some(key) == self.selected.as_ref())) {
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

fn source(snapshot: &SessionView, index: usize) -> Source {
    snapshot
        .sources
        .get(index)
        .copied()
        .map(Source::Entry)
        .unwrap_or(Source::Position(index))
}

fn pending_key(
    snapshot: &SessionView,
    call_id: &str,
    run_id: RunId,
    record: u64,
) -> Option<ToolKey> {
    if let Some(tool) = snapshot
        .tool_executions
        .iter()
        .rev()
        .find(|tool| tool.run_id == run_id && tool.call_id == call_id)
    {
        return (tool.result.is_none() && record >= tool.record_seq).then(|| ToolKey {
            source: Source::Entry(tool.entry_id),
            call_id: call_id.into(),
        });
    }
    // Compatibility with older snapshot producers: look only at the latest batch.
    for (index, message) in snapshot.messages.iter().enumerate().rev() {
        if let AgentMessage::Model(Message::Assistant(assistant)) = message {
            return assistant
                .content
                .iter()
                .any(|part| matches!(part, AssistantContent::ToolCall(call) if call.id == call_id))
                .then(|| ToolKey {
                    source: source(snapshot, index),
                    call_id: call_id.into(),
                });
        }
        if matches!(message, AgentMessage::Model(Message::ToolResult(result)) if result.tool_call_id == call_id)
        {
            return None;
        }
    }
    None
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
pub(super) fn fixture() -> SessionView {
    serde_json::from_value(serde_json::json!({
        "session_id":"session-test", "cwd":"/workspace", "status":"running",
        "active_run":1, "last_run":null, "record_seq":1, "event_seq":0,
        "messages":[], "error":null, "pending_approvals":[]
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_ai::{message::MessageOrigin, usage::Usage};
    use serde_json::json;
    use std::time::Instant;

    fn delta(sequence: u64, record: u64, run: u64, text: &str) -> RuntimeEvent {
        serde_json::from_value(json!({"session_id":"session-test", "event_seq":sequence,
            "record_seq":record, "event":{"type":"text_delta", "run_id":run, "text":text}}))
        .unwrap()
    }

    fn user(text: &str) -> AgentMessage {
        Message::User(rpi_ai::UserMessage {
            content: vec![UserContent::Text(text.into())],
        })
        .into()
    }

    fn assistant(text: &str) -> AgentMessage {
        Message::Assistant(rpi_ai::AssistantMessage {
            origin: MessageOrigin {
                provider: "local".into(),
                api: rpi_ai::ApiKind::OpenAiChat,
                model: "fixture".into(),
                endpoint: "http://localhost/v1".into(),
            },
            content: vec![AssistantContent::Text(text.into())],
            usage: Usage::default(),
            stop_reason: rpi_ai::StopReason::Stop,
        })
        .into()
    }

    fn output(transcript: &mut Transcript, snapshot: &SessionView, width: u16) -> String {
        transcript.prepare(snapshot, width);
        transcript
            .window(u16::MAX)
            .iter()
            .flat_map(|line| line.spans.iter().map(|span| span.content.as_ref()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn tool_message(id: &str, name: &str, args: serde_json::Value) -> AgentMessage {
        let mut message = assistant("");
        if let AgentMessage::Model(Message::Assistant(assistant)) = &mut message {
            assistant.content = vec![AssistantContent::ToolCall(rpi_ai::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.as_object().unwrap().clone(),
            })];
        }
        message
    }

    fn result(id: &str, content: &str, is_error: bool) -> AgentMessage {
        Message::ToolResult(rpi_ai::ToolResultMessage {
            tool_call_id: id.into(),
            content: content.into(),
            is_error,
        })
        .into()
    }

    fn progress(sequence: u64, record: u64, id: &str, stream: &str, text: &str) -> RuntimeEvent {
        serde_json::from_value(json!({"session_id":"session-test", "event_seq":sequence,
            "record_seq":record, "event":{"type":"tool_progress", "run_id":1,
            "call_id":id, "update":{"stream":stream,"text":text}}}))
        .unwrap()
    }

    #[test]
    fn disclosures_survive_resize_resync_and_detail_mode_without_reusing_call_ids() {
        let mut snapshot = fixture();
        snapshot.messages = vec![
            tool_message("same", "read", json!({"path":"first.rs"})),
            result("same", "FIRST_BODY", false),
            tool_message("same", "read", json!({"path":"second.rs"})),
            result("same", "SECOND_BODY", false),
        ];
        snapshot.sources = (1..=4).map(rpi_protocol::EntryId).collect();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.prepare(&snapshot, 80);
        transcript.window(20);
        transcript.toggle_browse();
        transcript.toggle_selected();
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("FIRST_BODY"));
        assert!(!text.contains("SECOND_BODY"));
        let reflows = transcript.reflows;
        transcript.prepare(&snapshot, 80);
        assert_eq!(
            transcript.reflows, reflows,
            "unchanged frames reuse block caches"
        );
        transcript.toggle_details();
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("FIRST_BODY") && text.contains("SECOND_BODY"));
        transcript.toggle_details();
        transcript.baseline(&snapshot);
        let text = output(&mut transcript, &snapshot, 35);
        assert!(text.contains("FIRST_BODY"));
        assert!(!text.contains("SECOND_BODY"));
        snapshot.messages = vec![
            tool_message("same", "read", json!({"path":"branch.rs"})),
            result("same", "BRANCH_BODY", false),
        ];
        snapshot.sources = vec![rpi_protocol::EntryId(5), rpi_protocol::EntryId(6)];
        snapshot.record_seq += 1;
        let text = output(&mut transcript, &snapshot, 80);
        assert!(
            !text.contains("BRANCH_BODY"),
            "a different declaring entry starts collapsed"
        );
    }

    #[test]
    fn parallel_live_output_accumulates_across_commits_and_settles_in_call_order() {
        let mut snapshot = fixture();
        let mut calls = tool_message("z", "bash", json!({"command":"FIRST_COMMAND"}));
        if let AgentMessage::Model(Message::Assistant(assistant)) = &mut calls {
            assistant
                .content
                .push(AssistantContent::ToolCall(rpi_ai::ToolCall {
                    id: "a".into(),
                    name: "bash".into(),
                    arguments: json!({"command":"SECOND_COMMAND"})
                        .as_object()
                        .unwrap()
                        .clone(),
                }));
        }
        snapshot.messages = vec![user("QUESTION"), calls];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.toggle_details();
        transcript.prepare(&snapshot, 80);
        let reflows = transcript.reflows;
        transcript.event(&progress(1, 1, "a", "stdout", "part"), &snapshot);
        transcript.prepare(&snapshot, 80);
        assert_eq!(
            transcript.reflows,
            reflows + 1,
            "only the changed tool reflows"
        );
        snapshot.record_seq = 2;
        transcript.sync(&snapshot);
        transcript.event(&progress(2, 1, "a", "stdout", "-two\n"), &snapshot);
        transcript.event(&progress(3, 2, "z", "stderr", "first error\n"), &snapshot);
        let text = output(&mut transcript, &snapshot, 80);
        assert!(
            text.contains("part-two"),
            "chunks append even when another reliable fact advances the snapshot"
        );
        assert!(text.find("FIRST_COMMAND") < text.find("SECOND_COMMAND"));
        snapshot.messages.push(result("z", "FIRST_FINAL", true));
        snapshot.record_seq = 3;
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("FIRST_FINAL"));
        assert!(
            text.contains("part-two"),
            "settling one tool preserves the other's live tail"
        );
        assert!(!text.contains("first error"));
        snapshot.messages.push(result("a", "SECOND_FINAL", false));
        snapshot.record_seq = 4;
        let text = output(&mut transcript, &snapshot, 80);
        assert_eq!(
            transcript
                .blocks
                .iter()
                .filter(|block| {
                    matches!(&block.content, Content::Tool(tool) if tool.call.id == "a")
                })
                .count(),
            1,
            "the result stays attached to its declaring call"
        );
        assert!(text.find("FIRST_FINAL") < text.find("SECOND_FINAL"));
        assert!(!text.contains("part-two"));
    }

    #[test]
    fn durable_tool_results_render_before_message_commit_and_survive_lag() {
        let mut snapshot = fixture();
        snapshot.messages = vec![tool_message(
            "call",
            "bash",
            json!({"command":"cargo test"}),
        )];
        snapshot.sources = vec![rpi_protocol::EntryId(8)];
        snapshot.tool_executions = serde_json::from_value(json!([{
            "entry_id":8,"run_id":1,"call_id":"call","started":true,
            "result":{"tool_call_id":"call","content":"FINAL_ERROR", "is_error":true},
            "details":{"exit_code":7,"stdout_artifact":"/tmp/full-stdout"}
        }]))
        .unwrap();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        let collapsed = output(&mut transcript, &snapshot, 80);
        assert!(collapsed.contains("Error"));
        assert!(!collapsed.contains("FINAL_ERROR"));
        assert!(!collapsed.contains("Exit code:"));
        assert!(!collapsed.contains("Full stdout:"));
        transcript.toggle_details();
        let text = output(&mut transcript, &snapshot, 80);
        for expected in [
            "FINAL_ERROR",
            "Exit code: 7",
            "Full stdout: /tmp/full-stdout",
            "Error",
        ] {
            assert!(
                text.contains(expected),
                "missing reliable display data {expected}"
            );
        }
        transcript.lagged(&snapshot);
        snapshot.messages.push(result("call", "FINAL_ERROR", true));
        snapshot.sources.push(rpi_protocol::EntryId(9));
        snapshot.record_seq += 1;
        let text = output(&mut transcript, &snapshot, 80);
        assert_eq!(
            text.matches("FINAL_ERROR").count(),
            1,
            "settled overlay reconciles with its message"
        );
        assert!(text.contains("Full stdout: /tmp/full-stdout"));
    }

    #[test]
    fn late_progress_for_a_reused_id_cannot_update_the_new_invocation() {
        let mut snapshot = fixture();
        snapshot.record_seq = 100;
        snapshot.messages = vec![tool_message(
            "reused",
            "bash",
            json!({"command":"NEW_COMMAND"}),
        )];
        snapshot.sources = vec![rpi_protocol::EntryId(8)];
        snapshot.tool_executions = serde_json::from_value(json!([{
            "entry_id":8,"run_id":1,"call_id":"reused","record_seq":100,
            "started":true,"result":null,"details":null
        }]))
        .unwrap();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.event(
            &progress(1, 90, "reused", "stdout", "OLD_OUTPUT"),
            &snapshot,
        );
        transcript.event(
            &progress(2, 100, "reused", "stdout", "NEW_OUTPUT"),
            &snapshot,
        );
        let collapsed = output(&mut transcript, &snapshot, 80);
        assert!(!collapsed.contains("NEW_OUTPUT"));
        transcript.toggle_details();
        let text = output(&mut transcript, &snapshot, 80);
        assert!(!text.contains("OLD_OUTPUT"));
        assert!(text.contains("NEW_OUTPUT"));
    }

    #[test]
    fn mouse_disclosure_keeps_header_at_its_viewport_row_and_ignores_other_areas() {
        let mut snapshot = fixture();
        snapshot.messages = vec![
            user("before\nmore context"),
            tool_message("call", "read", json!({"path":"file.rs"})),
            result(
                "call",
                &(0..40)
                    .map(|i| format!("body {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                false,
            ),
            assistant(&"following\n".repeat(40)),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.prepare(&snapshot, 76);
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
        transcript.prepare(&snapshot, 76);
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
        transcript.prepare(&snapshot, 76);
        transcript.window(10);
        assert_eq!(
            transcript.offsets[index] - transcript.visible_top,
            header_row
        );
        assert_eq!(transcript.blocks[index].rows.len(), 1);
        transcript.click(0, 0);
        assert!(
            !transcript.browsing(),
            "clicking outside the transcript returns focus to input"
        );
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
    fn reads_and_shell_results_stay_hidden_until_expanded() {
        let mut snapshot = fixture();
        let mut calls = assistant("");
        if let AgentMessage::Model(Message::Assistant(message)) = &mut calls {
            message.content = vec![
                AssistantContent::ToolCall(rpi_ai::ToolCall {
                    id: "read-1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"src/main.rs"}).as_object().unwrap().clone(),
                }),
                AssistantContent::ToolCall(rpi_ai::ToolCall {
                    id: "bash-1".into(),
                    name: "bash".into(),
                    arguments: json!({"command":"cargo test"}).as_object().unwrap().clone(),
                }),
            ];
        }
        snapshot.messages = vec![
            calls,
            Message::ToolResult(rpi_ai::ToolResultMessage {
                tool_call_id: "read-1".into(),
                content: "READ_BODY_SHOULD_BE_HIDDEN".into(),
                is_error: false,
            })
            .into(),
            Message::ToolResult(rpi_ai::ToolResultMessage {
                tool_call_id: "bash-1".into(),
                content: (0..20)
                    .map(|i| format!("shell row {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                is_error: false,
            })
            .into(),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("src/main.rs"));
        assert!(text.contains("cargo test"));
        assert!(!text.contains("READ_BODY_SHOULD_BE_HIDDEN"));
        assert!(!text.contains("shell row 0"));
        assert!(!text.contains("shell row 19"));
        assert_eq!(
            text.matches("cargo test").count(),
            1,
            "call and result form one block"
        );
        assert_eq!(transcript.window(u16::MAX).len(), 2);
        transcript.toggle_details();
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("READ_BODY_SHOULD_BE_HIDDEN"));
        assert!(text.contains("shell row 0"));
        assert!(text.contains("shell row 19"));
        transcript.toggle_details();
        transcript.prepare(&snapshot, 80);
        assert_eq!(transcript.window(u16::MAX).len(), 2);
    }

    #[test]
    fn adjacent_tools_have_no_gap_and_keep_message_separation_when_toggled() {
        let mut snapshot = fixture();
        snapshot.messages = vec![
            user("QUESTION"),
            tool_message("first", "bash", json!({"command":"FIRST_COMMAND"})),
            result("first", "FIRST_OUTPUT", false),
            tool_message("second", "bash", json!({"command":"SECOND_COMMAND"})),
            result("second", "SECOND_OUTPUT", true),
            assistant("ANSWER"),
        ];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.prepare(&snapshot, 80);
        let rows = transcript.window(u16::MAX);
        let first = rows
            .iter()
            .position(|row| row.to_string().contains("FIRST_COMMAND"))
            .unwrap();
        let second = rows
            .iter()
            .position(|row| row.to_string().contains("SECOND_COMMAND"))
            .unwrap();
        assert_eq!(second, first + 1);
        assert_eq!(rows[first - 1].width(), 0);
        assert_eq!(rows[second + 1].width(), 0);

        transcript.toggle_browse();
        transcript.toggle_selected();
        transcript.prepare(&snapshot, 80);
        assert_eq!(transcript.blocks[1].gap, 0);
        assert_eq!(transcript.blocks[2].gap, 1);
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.contains("FIRST_OUTPUT"));
        assert!(!text.contains("SECOND_OUTPUT"));
        transcript.toggle_selected();
        transcript.select_tool(1);
        transcript.toggle_selected();
        let text = output(&mut transcript, &snapshot, 80);
        assert!(!text.contains("FIRST_OUTPUT"));
        assert!(text.contains("SECOND_OUTPUT"));
    }

    #[test]
    fn command_output_stays_between_the_messages_that_preceded_and_followed_it() {
        let mut snapshot = fixture();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.notice("INITIAL_HELP");
        snapshot.messages = vec![user("QUESTION_ONE"), assistant("ANSWER_ONE")];
        snapshot.record_seq += 1;
        transcript.sync(&snapshot);
        transcript.prepare(&snapshot, 80);
        transcript.notice("HELP_OUTPUT");
        transcript.notice("HELP_SECOND");
        snapshot
            .messages
            .extend([user("QUESTION_TWO"), assistant("ANSWER_TWO")]);
        snapshot.record_seq += 1;
        transcript.sync(&snapshot);
        transcript.notice("ERROR_OUTPUT");
        snapshot
            .messages
            .extend([user("QUESTION_THREE"), assistant("ANSWER_THREE")]);
        snapshot.record_seq += 1;
        transcript.sync(&snapshot);
        for width in [80, 35, 80] {
            let text = output(&mut transcript, &snapshot, width);
            let positions = [
                "INITIAL_HELP",
                "QUESTION_ONE",
                "ANSWER_ONE",
                "HELP_OUTPUT",
                "HELP_SECOND",
                "QUESTION_TWO",
                "ANSWER_TWO",
                "ERROR_OUTPUT",
                "QUESTION_THREE",
                "ANSWER_THREE",
            ]
            .map(|marker| text.find(marker).unwrap());
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "conversation chronology changed at width {width}: {text}"
            );
            let rows = transcript.window(u16::MAX);
            transcript.window(4);
            transcript.scroll_lines(i16::MIN);
            for start in 0..=rows.len() - 4 {
                assert_eq!(transcript.window(4), rows[start..start + 4]);
                transcript.scroll_lines(1);
            }
            for start in (0..=rows.len() - 4).rev() {
                assert_eq!(transcript.window(4), rows[start..start + 4]);
                transcript.scroll_lines(-1);
            }
        }
        transcript.baseline(&snapshot);
        let text = output(&mut transcript, &snapshot, 80);
        assert!(text.find("HELP_OUTPUT") < text.find("QUESTION_TWO"));
        assert!(text.find("ERROR_OUTPUT") < text.find("QUESTION_THREE"));
    }

    #[test]
    fn events_reconcile_commits_retries_gaps_and_session_run_identity() {
        let mut snapshot = fixture();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        assert!(
            transcript.fragment,
            "subscribing to a running session cannot reconstruct earlier deltas"
        );
        transcript.prepare(&snapshot, 30);
        transcript.event(&delta(1, 1, 1, "first"), &snapshot);
        snapshot.event_seq = 2;
        transcript.sync(&snapshot);
        transcript.event(&delta(2, 1, 1, " second"), &snapshot);
        assert_eq!(
            transcript.text, "first second",
            "watch must not discard pending deltas"
        );
        let mut foreign = delta(3, 1, 1, "foreign");
        foreign.session_id = SessionId("other".into());
        transcript.event(&foreign, &snapshot);
        transcript.event(&delta(3, 1, 2, "stale run"), &snapshot);
        assert_eq!(transcript.text, "first second");
        snapshot.record_seq = 2;
        transcript.sync(&snapshot);
        transcript.event(&delta(4, 1, 1, "late committed text"), &snapshot);
        assert!(transcript.text.is_empty());
        transcript.event(&delta(5, 2, 1, "new"), &snapshot);
        let retry = serde_json::from_value(
            json!({"session_id":"session-test", "event_seq":6, "record_seq":2,
            "event":{"type":"model_retry","run_id":1,"retry":1,"reason":"retry"}}),
        )
        .unwrap();
        transcript.event(&retry, &snapshot);
        assert!(transcript.text.is_empty());
        transcript.event(&delta(8, 2, 1, "fragment"), &snapshot);
        assert_eq!(transcript.text, "fragment");
        assert!(transcript.fragment);
        // A watch update alone clears Running's temporary layer even without RunSettled.
        snapshot.active_run = None;
        transcript.sync(&snapshot);
        transcript.event(&delta(9, 2, 1, "late"), &snapshot);
        assert!(transcript.text.is_empty());
    }

    #[test]
    fn cached_history_is_reused_during_dense_updates_and_scrolling_stays_anchored() {
        let mut snapshot = fixture();
        let message = AgentMessage::Model(Message::User(rpi_ai::UserMessage {
            content: vec![UserContent::Text("A long history row 你好 é 👨‍👩‍👧‍👦".into())],
        }));
        snapshot.messages = vec![message; 2_000];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        let start = Instant::now();
        transcript.prepare(&snapshot, 60);
        let initial = start.elapsed();
        transcript.window(20);
        transcript.scroll(true);
        let anchored = transcript.top;
        let start = Instant::now();
        for sequence in 1..=1_000 {
            transcript.event(&delta(sequence, 1, 1, "x"), &snapshot);
            transcript.prepare(&snapshot, 60);
            assert_eq!(transcript.window(20).len(), 20);
        }
        assert_eq!(
            transcript.rebuilds, 1,
            "deltas must not rewrap committed history"
        );
        assert_eq!(
            transcript.top, anchored,
            "new output must preserve the viewport"
        );
        eprintln!(
            "2000 messages: initial wrap {initial:?}; 1000 deltas and visible windows {:?}; committed rebuilds {}",
            start.elapsed(),
            transcript.rebuilds
        );
        transcript.prepare(&snapshot, 30);
        assert_eq!(
            transcript.rebuilds, 2,
            "resize invalidates the wrapping cache once"
        );
        for _ in 0..1_000 {
            transcript.scroll(false);
        }
        assert_eq!(
            transcript.top, None,
            "scrolling to the bottom resumes following"
        );
    }

    #[test]
    fn line_scrolling_moves_by_rows_stays_anchored_and_resumes_following_at_bottom() {
        let snapshot = fixture();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.notice(
            &(0..100)
                .map(|row| format!("row {row}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        transcript.prepare(&snapshot, 40);
        assert_eq!(transcript.window(10)[0], Line::from("row 90"));
        transcript.scroll_lines(-3);
        assert_eq!(transcript.window(10)[0], Line::from("row 87"));
        transcript.notice("row 100");
        transcript.prepare(&snapshot, 40);
        assert_eq!(transcript.window(10)[0], Line::from("row 87"));
        transcript.scroll_lines(i16::MIN);
        assert_eq!(transcript.window(10)[0], Line::from("row 0"));
        transcript.scroll_lines(i16::MAX);
        assert_eq!(transcript.window(10)[0], Line::from("row 91"));
        assert_eq!(transcript.top, None);
        transcript.notice("row 101");
        transcript.prepare(&snapshot, 40);
        assert_eq!(transcript.window(10)[0], Line::from("row 92"));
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

    #[test]
    fn assistant_markdown_streams_and_commits_with_the_same_styled_body() {
        let body = "# 标题\n\n**bold** `inline`\n\n```rust\n\tlet x = 1;\n```";
        let mut snapshot = fixture();
        snapshot.messages = vec![user("**keep user source**")];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.event(&delta(1, 1, 1, body), &snapshot);
        transcript.prepare(&snapshot, 40);
        let draft = transcript.transient.clone();
        let reflows = transcript.reflows;
        transcript.prepare(&snapshot, 40);
        assert_eq!(transcript.reflows, reflows);
        snapshot.messages.push(assistant(body));
        snapshot.record_seq += 1;
        snapshot.active_run = None;
        transcript.prepare(&snapshot, 40);
        let committed = transcript.blocks[1].rows.clone();
        // Draft has a leading message gap and a status label; the bodies agree.
        assert_eq!(&draft[2..], &committed[1..]);
        assert!(transcript.transient.is_empty());
        assert!(output(&mut transcript, &snapshot, 40).contains("**keep user source**"));

        let area = Rect::new(0, 0, 40, committed.len() as u16);
        let mut buffer = Buffer::empty(area);
        Paragraph::new(committed.clone()).render(area, &mut buffer);
        assert!(
            buffer.content.iter().any(|cell| cell.symbol() == "b"
                && cell.modifier.contains(ratatui::style::Modifier::BOLD))
        );
    }

    #[test]
    fn markdown_resize_preserves_content_position_and_bottom_following() {
        let body = (0..60)
            .map(|index| {
                format!(
                    "Paragraph {index}: **你好 alpha beta gamma delta epsilon zeta eta theta**."
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut snapshot = fixture();
        snapshot.messages = vec![assistant(&body)];
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.prepare(&snapshot, 26);
        transcript.window(8);
        transcript.scroll_lines(-80);
        transcript.window(8);
        let top = transcript.visible_top;
        let source = transcript.blocks[0].sources[top];
        transcript.prepare(&snapshot, 52);
        assert_eq!(
            transcript.top,
            Some(row_at(&transcript.blocks[0].sources, source))
        );
        transcript.window(8);
        let new_source = transcript.blocks[0].sources[transcript.visible_top];
        assert!(new_source <= source && source - new_source < 100);
        transcript.scroll_lines(i16::MAX);
        transcript.prepare(&snapshot, 26);
        assert_eq!(transcript.top, None);
    }

    #[test]
    fn reading_a_draft_survives_resize_append_and_commit() {
        let body = (0..50)
            .map(|index| format!("- **item {index}** with some text"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut snapshot = fixture();
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        transcript.event(&delta(1, 1, 1, &body), &snapshot);
        transcript.prepare(&snapshot, 24);
        transcript.window(6);
        transcript.scroll_lines(-30);
        transcript.window(6);
        let source = transcript.transient_sources[transcript.visible_top];
        transcript.event(&delta(2, 1, 1, "\n- last item"), &snapshot);
        transcript.prepare(&snapshot, 48);
        assert_eq!(
            transcript.top,
            Some(row_at(&transcript.transient_sources, source))
        );
        transcript.window(6);
        let source = transcript.transient_sources[transcript.visible_top];
        snapshot
            .messages
            .push(assistant(&format!("{body}\n- last item")));
        snapshot.record_seq += 1;
        snapshot.active_run = None;
        // The app can synchronize the snapshot before asking for a frame.
        transcript.sync(&snapshot);
        transcript.prepare(&snapshot, 48);
        assert_eq!(
            transcript.top,
            Some(row_at(&transcript.blocks[0].sources, source))
        );
    }
}
