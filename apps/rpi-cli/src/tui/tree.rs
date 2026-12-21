//! Interactive `/tree` modal viewer for inspecting branches, checking out nodes, and forking.

use super::{
    input::Action,
    transcript::sanitize,
    view::{ACCENT, MUTED},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
};
use rpi_protocol::{ItemId, SessionId, SessionTreeNode, SessionTreeView, TreeNodeKind};
use std::collections::{BTreeMap, BTreeSet};

const PANEL_WIDTH: u16 = 104;

struct TreeRow {
    item_id: ItemId,
    prefix: String,
    node_kind: TreeNodeKind,
    preview: String,
    is_head: bool,
    on_active_path: bool,
}

#[derive(Default)]
pub(super) struct TreePanel {
    open: bool,
    rows: Vec<TreeRow>,
    head_item_id: Option<ItemId>,
    selected: usize,
    scroll: usize,
}

impl TreePanel {
    pub fn open(&mut self, tree: SessionTreeView) {
        self.open = true;
        self.head_item_id = tree.head_item_id.clone();
        self.rows = flatten_tree(&tree);
        self.selected = self
            .head_item_id
            .as_ref()
            .and_then(|head| self.rows.iter().position(|r| &r.item_id == head))
            .unwrap_or(0);
        self.scroll = 0;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) -> bool {
        if self.open {
            self.open = false;
            true
        } else {
            false
        }
    }

    pub fn event(&mut self, event: &Event, current_id: &SessionId) -> Action {
        if !self.open {
            return Action::None;
        }
        if let Event::Mouse(mouse) = event {
            return match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.move_selection(-1);
                    Action::Changed
                }
                MouseEventKind::ScrollDown => {
                    self.move_selection(1);
                    Action::Changed
                }
                _ => Action::None,
            };
        }
        if matches!(event, Event::Resize(_, _)) {
            return Action::Changed;
        }
        let Event::Key(key) = event else {
            return Action::None;
        };
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.close();
                Action::Changed
            }
            KeyCode::Char('c') if control => {
                self.close();
                Action::Changed
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_selection(-1);
                Action::Changed
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_selection(1);
                Action::Changed
            }
            KeyCode::Enter => {
                let Some(row) = self.rows.get(self.selected) else {
                    return Action::None;
                };
                let target = row.item_id.clone();
                self.close();
                Action::CheckoutNode(Some(target))
            }
            KeyCode::Char('0') => {
                self.close();
                Action::CheckoutNode(None)
            }
            KeyCode::Char('f') => {
                let Some(row) = self.rows.get(self.selected) else {
                    return Action::None;
                };
                let target = row.item_id.clone();
                self.close();
                Action::ForkSession {
                    session_id: current_id.clone(),
                    from_item_id: Some(target),
                }
            }
            _ => Action::None,
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        if !self.open {
            return;
        }
        let area = modal_area(frame.area());
        if area.width < 28 || area.height < 8 {
            return;
        }
        frame.render_widget(Clear, area);

        let head_label = self
            .head_item_id
            .as_ref()
            .map_or_else(|| "root".to_owned(), |id| short_id(id.as_str()));
        let title = format!(
            " Conversation Tree · {} nodes · head {head_label} ",
            self.rows.len()
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(Line::from(Span::styled(
                title,
                Style::default().fg(ACCENT).bold(),
            )))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let layout = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
        let visible_rows = layout[0].height as usize;
        self.ensure_scroll(visible_rows);

        if self.rows.is_empty() {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "Empty session tree (head at root). Send a prompt to start history.",
                    Style::default().fg(MUTED),
                ))),
                layout[0],
            );
        } else {
            let width = layout[0].width as usize;
            let lines: Vec<Line<'static>> = self
                .rows
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(visible_rows)
                .map(|(idx, row)| render_row(row, idx == self.selected, width))
                .collect();
            frame.render_widget(Paragraph::new(lines), layout[0]);
        }

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "↑↓ move · Enter checkout · f fork from node · 0 checkout root · Esc close",
                Style::default().fg(MUTED),
            ))),
            layout[1],
        );
    }

    fn move_selection(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.rows.len() - 1;
        self.selected = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            (self.selected + delta as usize).min(last)
        };
    }

    fn ensure_scroll(&mut self, visible_rows: usize) {
        if visible_rows == 0 || self.rows.is_empty() {
            self.scroll = 0;
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible_rows {
            self.scroll = self.selected + 1 - visible_rows;
        }
    }
}

fn flatten_tree(tree: &SessionTreeView) -> Vec<TreeRow> {
    let mut by_id: BTreeMap<ItemId, &SessionTreeNode> = BTreeMap::new();
    let mut children: BTreeMap<Option<ItemId>, Vec<&SessionTreeNode>> = BTreeMap::new();
    for node in &tree.nodes {
        by_id.insert(node.item_id.clone(), node);
        children
            .entry(node.parent_item_id.clone())
            .or_default()
            .push(node);
    }

    // Collect active path by walking from head_item_id back to root.
    let mut active_path = BTreeSet::new();
    let mut cursor = tree.head_item_id.clone();
    while let Some(id) = cursor {
        if !active_path.insert(id.clone()) {
            break;
        }
        cursor = by_id.get(&id).and_then(|n| n.parent_item_id.clone());
    }

    let mut out = Vec::with_capacity(tree.nodes.len());
    let mut visited = BTreeSet::new();
    if let Some(roots) = children.get(&None) {
        for (idx, root) in roots.iter().enumerate() {
            let is_last = idx + 1 == roots.len();
            dfs_visit(
                root,
                "",
                roots.len() > 1,
                is_last,
                &children,
                tree.head_item_id.as_ref(),
                &active_path,
                &mut visited,
                &mut out,
            );
        }
    }
    // Safety net: append any disconnected nodes so none are ever dropped.
    for node in &tree.nodes {
        if visited.insert(node.item_id.clone()) {
            out.push(build_row(
                node,
                String::new(),
                tree.head_item_id.as_ref(),
                &active_path,
            ));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn dfs_visit(
    node: &SessionTreeNode,
    indent: &str,
    show_connector: bool,
    is_last: bool,
    children: &BTreeMap<Option<ItemId>, Vec<&SessionTreeNode>>,
    head: Option<&ItemId>,
    active_path: &BTreeSet<ItemId>,
    visited: &mut BTreeSet<ItemId>,
    out: &mut Vec<TreeRow>,
) {
    if !visited.insert(node.item_id.clone()) {
        return;
    }
    let prefix = if show_connector {
        let branch = if is_last { "└─ " } else { "├─ " };
        format!("{indent}{branch}")
    } else {
        indent.to_owned()
    };
    out.push(build_row(node, prefix, head, active_path));

    let next_indent = if show_connector {
        if is_last {
            format!("{indent}   ")
        } else {
            format!("{indent}│  ")
        }
    } else {
        indent.to_owned()
    };
    if let Some(kids) = children.get(&Some(node.item_id.clone())) {
        let multi = kids.len() > 1;
        for (idx, child) in kids.iter().enumerate() {
            let child_last = idx + 1 == kids.len();
            dfs_visit(
                child,
                &next_indent,
                multi,
                child_last,
                children,
                head,
                active_path,
                visited,
                out,
            );
        }
    }
}

fn build_row(
    node: &SessionTreeNode,
    prefix: String,
    head: Option<&ItemId>,
    active_path: &BTreeSet<ItemId>,
) -> TreeRow {
    let is_head = head == Some(&node.item_id);
    let on_active_path = active_path.contains(&node.item_id);
    let preview = node
        .preview
        .as_deref()
        .map(sanitize)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{:?}", node.node_kind));
    TreeRow {
        item_id: node.item_id.clone(),
        prefix,
        node_kind: node.node_kind,
        preview,
        is_head,
        on_active_path,
    }
}

fn render_row(row: &TreeRow, selected: bool, width: usize) -> Line<'static> {
    let pointer = if selected { "› " } else { "  " };
    let (marker, marker_color) = if row.is_head {
        ("● ", Color::Green)
    } else if row.on_active_path {
        ("◆ ", Color::Cyan)
    } else {
        ("○ ", MUTED)
    };
    let (badge, badge_color) = match row.node_kind {
        TreeNodeKind::User => ("[user]", Color::Blue),
        TreeNodeKind::Assistant => ("[asst]", ACCENT),
        TreeNodeKind::ToolResult => ("[tool]", Color::Yellow),
        TreeNodeKind::Compaction => ("[cmp] ", Color::Magenta),
    };
    let id_tag = format!(" {}", short_id(row.item_id.as_str()));
    let head_tag = if row.is_head { " (head)" } else { "" };

    let used = 2 + row.prefix.chars().count() + 2 + badge.len() + 1 + id_tag.len() + head_tag.len();
    let preview_budget = width.saturating_sub(used).max(12);
    let preview = truncate_chars(&row.preview, preview_budget);

    let text_style = if selected {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else if row.on_active_path {
        Style::default()
    } else {
        Style::default().fg(MUTED)
    };

    Line::from(vec![
        Span::styled(
            pointer,
            if selected {
                Style::default().fg(ACCENT).bold()
            } else {
                Style::default()
            },
        ),
        Span::styled(row.prefix.clone(), Style::default().fg(MUTED)),
        Span::styled(marker, Style::default().fg(marker_color)),
        Span::styled(format!("{badge} "), Style::default().fg(badge_color)),
        Span::styled(preview, text_style),
        Span::styled(id_tag, Style::default().fg(MUTED)),
        Span::styled(head_tag, Style::default().fg(Color::Green).bold()),
    ])
}

fn short_id(id: &str) -> String {
    if id.len() <= 10 {
        id.to_owned()
    } else {
        format!("…{}", &id[id.len() - 6..])
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn modal_area(area: Rect) -> Rect {
    let width = area.width.saturating_sub(4).min(PANEL_WIDTH);
    let height = area.height.saturating_sub(4).clamp(8, 24).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};
    use rpi_protocol::{Sequence, Timestamp};

    fn sample_tree() -> SessionTreeView {
        let ts: Timestamp = "2026-12-21T10:00:00Z".parse().unwrap();
        let n1: ItemId = "itm_000001".parse().unwrap();
        let n2: ItemId = "itm_000002".parse().unwrap();
        let n3: ItemId = "itm_000003".parse().unwrap();
        SessionTreeView {
            session_id: "ses_tree01".parse().unwrap(),
            head_item_id: Some(n2.clone()),
            record_seq: Sequence::new(3),
            nodes: vec![
                SessionTreeNode {
                    item_id: n1.clone(),
                    parent_item_id: None,
                    node_kind: TreeNodeKind::User,
                    run_id: None,
                    step_index: None,
                    on_active_path: true,
                    preview: Some("Initial prompt".into()),
                    created_at: ts.clone(),
                    items: Vec::new(),
                },
                SessionTreeNode {
                    item_id: n2.clone(),
                    parent_item_id: Some(n1.clone()),
                    node_kind: TreeNodeKind::Assistant,
                    run_id: None,
                    step_index: None,
                    on_active_path: true,
                    preview: Some("Active reply".into()),
                    created_at: ts.clone(),
                    items: Vec::new(),
                },
                SessionTreeNode {
                    item_id: n3,
                    parent_item_id: Some(n1),
                    node_kind: TreeNodeKind::Assistant,
                    run_id: None,
                    step_index: None,
                    on_active_path: false,
                    preview: Some("Alternate branch reply".into()),
                    created_at: ts,
                    items: Vec::new(),
                },
            ],
        }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn tree_panel_selects_head_renders_branches_and_emits_checkout_and_fork() {
        let sid: SessionId = "ses_tree01".parse().unwrap();
        let mut panel = TreePanel::default();
        panel.open(sample_tree());
        assert!(panel.is_open());
        assert_eq!(panel.selected, 1);

        // Render check
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal.draw(|frame| panel.draw(frame)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(rendered.contains("Conversation Tree"));
        assert!(rendered.contains("Initial prompt"));
        assert!(rendered.contains("Active reply"));
        assert!(rendered.contains("Alternate branch reply"));

        // Move down to alternate branch (itm_000003) and press Enter -> CheckoutNode
        assert_eq!(panel.event(&key(KeyCode::Down), &sid), Action::Changed);
        assert_eq!(
            panel.event(&key(KeyCode::Enter), &sid),
            Action::CheckoutNode(Some("itm_000003".parse().unwrap()))
        );
        assert!(!panel.is_open());

        // Reopen and press `f` on head -> ForkSession from itm_000002
        panel.open(sample_tree());
        assert_eq!(
            panel.event(&key(KeyCode::Char('f')), &sid),
            Action::ForkSession {
                session_id: sid.clone(),
                from_item_id: Some("itm_000002".parse().unwrap()),
            }
        );
        assert!(!panel.is_open());

        // Reopen and press `0` -> CheckoutNode(None) (root)
        panel.open(sample_tree());
        assert_eq!(
            panel.event(&key(KeyCode::Char('0')), &sid),
            Action::CheckoutNode(None)
        );
    }
}
