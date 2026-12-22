//! Immutable conversation tree (`SessionTree`) with `head` pointer and reverse UI-item indexing.

use crate::{AssistantBlock, CompactionNode, HistoryNode, NodePayload, StoreError};
use rpi_protocol::ItemId;
use std::collections::{BTreeMap, BTreeSet};

/// Immutable conversation tree storing append-only [`HistoryNode`]s and the active branch `head`.
///
/// Maintains an `item_to_node` reverse index so any UI card [`ItemId`] (including individual
/// reasoning, text, or tool-call cards projected from a multi-block `Assistant` node) resolves
/// deterministically back to its owning [`HistoryNode`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionTree {
    nodes: BTreeMap<ItemId, HistoryNode>,
    order: Vec<ItemId>,
    children: BTreeMap<Option<ItemId>, Vec<ItemId>>,
    item_to_node: BTreeMap<ItemId, ItemId>,
    head: Option<ItemId>,
}

impl SessionTree {
    /// Resolves a tree node ID or any projected UI child [`ItemId`] to its owning [`HistoryNode::id`].
    #[must_use]
    pub fn resolve_node_id(&self, id: &ItemId) -> Option<&ItemId> {
        if self.nodes.contains_key(id) {
            return Some(self.nodes.get_key_value(id)?.0);
        }
        self.item_to_node.get(id)
    }

    /// Returns the currently selected active branch head node ID, or `None` for an empty context.
    #[must_use]
    pub const fn head(&self) -> Option<&ItemId> {
        self.head.as_ref()
    }

    /// Borrows a node by its [`HistoryNode::id`].
    #[must_use]
    pub fn get(&self, id: &ItemId) -> Option<&HistoryNode> {
        self.nodes.get(id)
    }

    /// Returns `true` if a node with `id` already exists in the tree.
    #[must_use]
    pub fn contains_node(&self, id: &ItemId) -> bool {
        self.nodes.contains_key(id)
    }

    /// Returns `true` if `id` is already used as a node ID or projected child item ID.
    #[must_use]
    pub fn contains_any_item_id(&self, id: &ItemId) -> bool {
        self.nodes.contains_key(id) || self.item_to_node.contains_key(id)
    }

    /// Returns the total number of immutable nodes stored across all branches.
    #[must_use]
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Returns `true` when the tree contains no nodes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Returns all nodes across all branches in append/topological order.
    #[must_use]
    pub fn all_nodes(&self) -> Vec<&HistoryNode> {
        self.order
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .collect()
    }

    /// Returns the child node IDs directly descending from `parent` (`None` for root nodes).
    #[must_use]
    pub fn children_of(&self, parent: Option<&ItemId>) -> &[ItemId] {
        self.children
            .get(&parent.cloned())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Walks the ancestor chain ending at `tip` in chronological (root-to-leaf) order.
    ///
    /// # Errors
    /// Returns [`StoreError::UnknownItem`] if `tip` or any parent is missing, or
    /// [`StoreError::Invalid`] if a cycle is detected.
    pub fn ancestors_of(&self, tip: Option<&ItemId>) -> Result<Vec<&HistoryNode>, StoreError> {
        let mut visited = BTreeSet::new();
        let mut path = Vec::new();
        let mut cursor = tip;
        while let Some(id) = cursor {
            if !visited.insert(id) {
                return Err(StoreError::Invalid(
                    "conversation tree contains a cycle".into(),
                ));
            }
            let node = self
                .nodes
                .get(id)
                .ok_or_else(|| StoreError::UnknownItem(id.clone()))?;
            path.push(node);
            cursor = node.parent_id.as_ref();
        }
        path.reverse();
        Ok(path)
    }

    /// Returns the chronological root-to-head nodes along the currently active branch.
    #[must_use]
    pub fn active_nodes(&self) -> Vec<&HistoryNode> {
        self.ancestors_of(self.head.as_ref())
            .expect("validated session tree active path is always acyclic and present")
    }

    /// Returns the set of node IDs on the currently active branch.
    #[must_use]
    pub fn active_node_ids(&self) -> BTreeSet<ItemId> {
        self.active_nodes()
            .into_iter()
            .map(|node| node.id.clone())
            .collect()
    }

    /// Validates tool-call pairing along the ancestor path ending at `tip` and returns any
    /// tool `call_id`s still awaiting a matching `ToolResult` node.
    ///
    /// # Errors
    /// Fails if `tip` is unknown or if tool calls/results violate ordering or batch boundaries.
    pub fn pending_calls_at(&self, tip: Option<&ItemId>) -> Result<Vec<String>, StoreError> {
        let path = self.ancestors_of(tip)?;
        pending_calls_in_slice(&path)
    }

    /// Validates every compaction boundary along the ancestor path ending at `tip` and returns
    /// the effective retained nodes after applying compaction checkpoints.
    ///
    /// # Errors
    /// Fails with [`StoreError::InvalidCompactionBoundary`] or [`StoreError::Invalid`] if any
    /// compaction or tool boundary on the path is invalid.
    pub fn effective_nodes_at(
        &self,
        tip: Option<&ItemId>,
    ) -> Result<Vec<&HistoryNode>, StoreError> {
        let path = self.ancestors_of(tip)?;
        let mut effective: Vec<&HistoryNode> = Vec::with_capacity(path.len());
        for node in path {
            if let NodePayload::Compaction(compaction) = &node.payload {
                let retained_idx = validate_compaction_against_effective(compaction, &effective)?;
                let mut next = Vec::with_capacity(1 + effective.len() - retained_idx);
                next.push(node);
                next.extend_from_slice(&effective[retained_idx..]);
                effective = next;
            } else {
                effective.push(node);
            }
        }
        pending_calls_in_slice(&effective)?;
        Ok(effective)
    }

    pub(crate) fn insert(&mut self, node: HistoryNode) {
        let node_id = node.id.clone();
        let parent_id = node.parent_id.clone();
        for item_id in node.owned_item_ids() {
            self.item_to_node.insert(item_id, node_id.clone());
        }
        self.item_to_node.insert(node_id.clone(), node_id.clone());
        self.children
            .entry(parent_id)
            .or_default()
            .push(node_id.clone());
        self.order.push(node_id.clone());
        self.nodes.insert(node_id.clone(), node);
        self.head = Some(node_id);
    }

    pub(crate) fn set_head(&mut self, head: Option<ItemId>) {
        self.head = head;
    }
}

/// Validates tool call/result ordering across a chronological sequence of [`HistoryNode`]s,
/// returning any `call_id`s still awaiting results.
pub(crate) fn pending_calls_in_slice(nodes: &[&HistoryNode]) -> Result<Vec<String>, StoreError> {
    let mut pending: Vec<String> = Vec::new();
    for node in nodes {
        match &node.payload {
            NodePayload::Assistant(assistant) => {
                if !pending.is_empty() {
                    return Err(StoreError::Invalid(
                        "assistant node before pending tool calls settled".into(),
                    ));
                }
                for block in &assistant.content {
                    if let AssistantBlock::ToolCall { id, .. } = block {
                        if id.is_empty() || pending.contains(id) {
                            return Err(StoreError::Invalid(
                                "empty or duplicate tool call id".into(),
                            ));
                        }
                        pending.push(id.clone());
                    }
                }
            }
            NodePayload::ToolResult(result) => {
                if pending.first().map(String::as_str) != Some(result.call_id.as_str()) {
                    return Err(StoreError::Invalid(
                        "tool results must match assistant tool call order".into(),
                    ));
                }
                pending.remove(0);
            }
            NodePayload::User(_) if !pending.is_empty() => {
                return Err(StoreError::Invalid(
                    "user node cannot split an unsettled tool batch".into(),
                ));
            }
            NodePayload::User(_) | NodePayload::Compaction(_) => {}
        }
    }
    Ok(pending)
}

pub(crate) fn validate_compaction_against_effective(
    compaction: &CompactionNode,
    effective: &[&HistoryNode],
) -> Result<usize, StoreError> {
    if compaction.summary.trim().is_empty() {
        return Err(StoreError::InvalidCompactionBoundary(
            "compaction summary must not be blank".into(),
        ));
    }
    let retained_idx = effective
        .iter()
        .position(|node| node.id == compaction.retained_from)
        .ok_or_else(|| {
            StoreError::InvalidCompactionBoundary(
                "compaction retained_from node is outside active context".into(),
            )
        })?;
    if retained_idx == 0 {
        return Err(StoreError::InvalidCompactionBoundary(
            "compaction must summarize a non-empty prefix before retained_from".into(),
        ));
    }
    if effective[retained_idx - 1].id != compaction.summarized_through {
        return Err(StoreError::InvalidCompactionBoundary(
            "compaction summarized_through must immediately precede retained_from".into(),
        ));
    }
    if !pending_calls_in_slice(&effective[..retained_idx])?.is_empty() {
        return Err(StoreError::InvalidCompactionBoundary(
            "compaction boundary cannot split an unsettled tool call batch".into(),
        ));
    }
    Ok(retained_idx)
}
