//! Generic cursor-paginated list envelope and sort ordering.

use crate::Sequence;
use serde::{Deserialize, Serialize};

/// Ordering direction for paginated list queries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// Oldest or smallest items first.
    #[default]
    Asc,
    /// Newest or largest items first.
    Desc,
}

/// Optional consistency metadata attached to a paginated list response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ListMeta {
    /// Authoritative durable record sequence at which the page snapshot was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_seq: Option<Sequence>,
}

/// Generic cursor-pagination parameters shared across paginated list endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PageQuery {
    /// Opaque pagination cursor returned by a previous [`ListPage::next_cursor`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Maximum number of records to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Uniform cursor-paginated response envelope shared across all list endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ListPage<T> {
    /// Page items in the requested sort order.
    pub data: Vec<T>,
    /// Whether additional items exist beyond this page.
    pub has_more: bool,
    /// Opaque cursor to pass on the next request when `has_more` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Optional snapshot consistency metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<ListMeta>,
}
