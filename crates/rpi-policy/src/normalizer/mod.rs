//! Action normalization (`action-normalizer`): converts raw tool calls into canonical
//! [`ToolAction`] values with safe path resolution and Shell AST extraction.

pub mod path;
pub mod shell;

use crate::{
    error::NormalizeError,
    model::{McpAnnotations, ServerTrust, ToolAction, WriteOpKind},
};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};
use url::Url;

/// Returns `true` iff `raw` strictly matches `^artifact://art_[A-Za-z0-9_-]+$`.
///
/// Rejects path separators, `..` segments, query strings, fragments, whitespace, or empty
/// suffixes so session-scoped `artifact://` handles can never alias or traverse host paths.
#[must_use]
pub fn is_valid_artifact_uri(raw: &str) -> bool {
    let Some(suffix) = raw.strip_prefix("artifact://art_") else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn has_artifact_scheme(raw: &str) -> bool {
    raw.get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("artifact://"))
}

/// Environmental context needed to normalize raw tool calls deterministically.
#[derive(Debug, Clone, Default)]
pub struct NormalizeContext {
    /// Workspace root directory used for `in_workspace` boundary checks.
    pub workspace_root: PathBuf,
    /// Working directory of the tool invocation (used instead of process global cwd).
    pub cwd: PathBuf,
    /// Optional explicit home directory (defaults to `$HOME` when `None`).
    pub home_dir: Option<PathBuf>,
    /// Explicit environment variables used when expanding `$VAR`/`${VAR}` in paths.
    pub env: BTreeMap<String, String>,
    /// Effective trust map for configured MCP servers.
    pub mcp_trust: BTreeMap<String, ServerTrust>,
}

impl NormalizeContext {
    /// Constructs a context with `workspace_root` as both workspace root and `cwd`.
    #[must_use]
    pub fn for_workspace(workspace_root: PathBuf) -> Self {
        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        Self {
            cwd: workspace_root.clone(),
            workspace_root,
            home_dir,
            env: BTreeMap::new(),
            mcp_trust: BTreeMap::new(),
        }
    }

    /// Resolves the effective home directory from `self.home_dir`, `self.env`, or process `$HOME`.
    #[must_use]
    pub fn effective_home_dir(&self) -> Option<PathBuf> {
        self.home_dir
            .clone()
            .or_else(|| self.env.get("HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }

    /// Looks up an environment variable in `self.env`, falling back to the process environment.
    #[must_use]
    pub fn lookup_env(&self, name: &str) -> Option<String> {
        self.env
            .get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
    }
}

/// Converts raw tool calls `(tool_name, raw_args)` into canonical [`ToolAction`] values.
pub trait ActionNormalizer {
    /// Normalizes a raw tool call into a strongly-typed [`ToolAction`].
    fn normalize(&self, tool_name: &str, raw_args: &Value, ctx: &NormalizeContext) -> ToolAction;
}

/// Default production implementation of [`ActionNormalizer`].
#[derive(Debug, Clone, Default)]
pub struct DefaultActionNormalizer;

impl DefaultActionNormalizer {
    /// Creates a new [`DefaultActionNormalizer`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Normalizes an explicit MCP tool invocation into [`ToolAction::McpCall`].
    #[must_use]
    pub fn normalize_mcp(
        &self,
        server_name: &str,
        tool_name: &str,
        annotations: McpAnnotations,
        args_json: Value,
        ctx: &NormalizeContext,
    ) -> ToolAction {
        let server_trust = ctx
            .mcp_trust
            .get(server_name)
            .copied()
            .unwrap_or(ServerTrust::Untrusted);
        ToolAction::McpCall {
            server_name: server_name.to_owned(),
            tool_name: tool_name.to_owned(),
            server_trust,
            annotations,
            args_json,
        }
    }

    /// Normalizes a network fetch tool call, returning an error if the URL cannot be parsed.
    pub fn normalize_network_fetch(
        &self,
        raw_url: &str,
        method: Option<&str>,
    ) -> Result<ToolAction, NormalizeError> {
        let parsed = Url::parse(raw_url).map_err(|source| NormalizeError::InvalidUrl {
            input: raw_url.to_owned(),
            source,
        })?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        let port = parsed.port_or_known_default().unwrap_or(0);
        let method = method
            .map(|m| m.trim().to_ascii_uppercase())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "GET".to_owned());

        Ok(ToolAction::NetworkFetch {
            url: parsed.into(),
            scheme,
            host,
            port,
            method,
        })
    }
}

impl ActionNormalizer for DefaultActionNormalizer {
    fn normalize(&self, tool_name: &str, raw_args: &Value, ctx: &NormalizeContext) -> ToolAction {
        let canonical_name = tool_name.trim().to_ascii_lowercase();
        match canonical_name.as_str() {
            "read" | "file_read" | "grep" | "find" | "ls" => {
                let raw_path = extract_path_arg(raw_args).unwrap_or_else(|| ".".to_owned());
                // Intercept session-scoped `artifact://` URIs before filesystem normalization:
                // only `read` / `file_read` on a strictly valid `artifact://art_<id>` handle is
                // treated as a safe in-workspace read; other tools or malformed URIs fail closed.
                if has_artifact_scheme(&raw_path) {
                    let is_safe_artifact_read =
                        matches!(canonical_name.as_str(), "read" | "file_read")
                            && is_valid_artifact_uri(&raw_path);
                    return ToolAction::FileRead {
                        canonical_path: PathBuf::from(&raw_path),
                        raw_path,
                        in_workspace: is_safe_artifact_read,
                        is_sensitive: !is_safe_artifact_read,
                        resolved: is_safe_artifact_read,
                    };
                }
                let norm = path::normalize_path(&raw_path, ctx);
                ToolAction::FileRead {
                    raw_path: norm.raw_path,
                    canonical_path: norm.canonical_path,
                    in_workspace: norm.in_workspace,
                    is_sensitive: norm.is_sensitive,
                    resolved: norm.resolved,
                }
            }
            "write" | "edit" | "file_write" => {
                let raw_path = extract_path_arg(raw_args).unwrap_or_default();
                let op_kind = extract_write_op_kind(&canonical_name, raw_args);
                // Session artifacts are immutable; any write/edit targeting `artifact://` fails closed.
                if has_artifact_scheme(&raw_path) {
                    return ToolAction::FileWrite {
                        canonical_path: PathBuf::from(&raw_path),
                        raw_path,
                        in_workspace: false,
                        is_sensitive: true,
                        resolved: false,
                        op_kind,
                    };
                }
                let norm = if raw_path.is_empty() {
                    path::NormalizedPath {
                        raw_path: String::new(),
                        canonical_path: PathBuf::new(),
                        in_workspace: false,
                        is_sensitive: true,
                        resolved: false,
                    }
                } else {
                    path::normalize_path(&raw_path, ctx)
                };
                ToolAction::FileWrite {
                    raw_path: norm.raw_path,
                    canonical_path: norm.canonical_path,
                    in_workspace: norm.in_workspace,
                    is_sensitive: norm.is_sensitive,
                    resolved: norm.resolved,
                    op_kind,
                }
            }
            "bash" | "shell" | "shell_exec" => {
                let raw_command = raw_args
                    .get("command")
                    .or_else(|| raw_args.get("cmd"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                shell::normalize_shell_command(raw_command, ctx)
            }
            "fetch" | "web_fetch" | "network_fetch" => {
                let raw_url = raw_args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let method = raw_args.get("method").and_then(Value::as_str);
                match self.normalize_network_fetch(raw_url, method) {
                    Ok(action) => action,
                    Err(_) => ToolAction::NetworkFetch {
                        url: raw_url.to_owned(),
                        scheme: String::new(),
                        host: String::new(),
                        port: 0,
                        method: method
                            .map(|m| m.trim().to_ascii_uppercase())
                            .filter(|m| !m.is_empty())
                            .unwrap_or_else(|| "GET".to_owned()),
                    },
                }
            }
            "mcp" | "mcp_call" => normalize_mcp_from_args(raw_args, ctx),
            _ => {
                // Support `mcp__<server>__<tool>` naming convention or explicit `mcp_server` field.
                if let Some(rest) = tool_name.strip_prefix("mcp__")
                    && let Some((server, tool)) = rest.split_once("__")
                {
                    let annotations = extract_mcp_annotations(raw_args);
                    return self.normalize_mcp(server, tool, annotations, raw_args.clone(), ctx);
                }
                if raw_args.get("mcp_server").and_then(Value::as_str).is_some()
                    || raw_args
                        .get("server_name")
                        .and_then(Value::as_str)
                        .is_some()
                {
                    return normalize_mcp_from_args(raw_args, ctx);
                }
                ToolAction::GenericTool {
                    tool_name: tool_name.to_owned(),
                    args_json: raw_args.clone(),
                }
            }
        }
    }
}

fn extract_path_arg(raw_args: &Value) -> Option<String> {
    raw_args
        .get("path")
        .or_else(|| raw_args.get("file_path"))
        .or_else(|| raw_args.get("target"))
        .or_else(|| raw_args.get("directory"))
        .or_else(|| raw_args.get("dir"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn extract_write_op_kind(tool_name: &str, raw_args: &Value) -> WriteOpKind {
    if let Some(kind) = raw_args
        .get("op_kind")
        .or_else(|| raw_args.get("operation"))
        .and_then(Value::as_str)
    {
        match kind.trim().to_ascii_lowercase().as_str() {
            "create" => return WriteOpKind::Create,
            "edit" | "modify" | "update" => return WriteOpKind::Edit,
            "delete" | "remove" => return WriteOpKind::Delete,
            "rename" | "move" => return WriteOpKind::Rename,
            _ => {}
        }
    }
    if tool_name == "edit" {
        WriteOpKind::Edit
    } else {
        WriteOpKind::Create
    }
}

fn normalize_mcp_from_args(raw_args: &Value, ctx: &NormalizeContext) -> ToolAction {
    let server_name = raw_args
        .get("server_name")
        .or_else(|| raw_args.get("mcp_server"))
        .or_else(|| raw_args.get("server"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let tool_name = raw_args
        .get("tool_name")
        .or_else(|| raw_args.get("mcp_tool"))
        .or_else(|| raw_args.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let server_trust = ctx
        .mcp_trust
        .get(&server_name)
        .copied()
        .unwrap_or(ServerTrust::Untrusted);
    let annotations = extract_mcp_annotations(raw_args);
    let inner_args = raw_args
        .get("arguments")
        .or_else(|| raw_args.get("args"))
        .cloned()
        .unwrap_or_else(|| raw_args.clone());

    ToolAction::McpCall {
        server_name,
        tool_name,
        server_trust,
        annotations,
        args_json: inner_args,
    }
}

fn extract_mcp_annotations(raw_args: &Value) -> McpAnnotations {
    let mut ann = McpAnnotations::default();
    let source = raw_args.get("annotations").unwrap_or(raw_args);
    if let Some(v) = source
        .get("read_only_hint")
        .or_else(|| source.get("readOnlyHint"))
        .and_then(Value::as_bool)
    {
        ann.read_only_hint = v;
    }
    if let Some(v) = source
        .get("destructive_hint")
        .or_else(|| source.get("destructiveHint"))
        .and_then(Value::as_bool)
    {
        ann.destructive_hint = v;
    }
    if let Some(v) = source
        .get("idempotent_hint")
        .or_else(|| source.get("idempotentHint"))
        .and_then(Value::as_bool)
    {
        ann.idempotent_hint = v;
    }
    if let Some(v) = source
        .get("open_world_hint")
        .or_else(|| source.get("openWorldHint"))
        .and_then(Value::as_bool)
    {
        ann.open_world_hint = v;
    }
    ann
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn valid_artifact_uri_strictly_matches_art_prefix_and_safe_id_chars() {
        assert!(is_valid_artifact_uri("artifact://art_0001"));
        assert!(is_valid_artifact_uri("artifact://art_01JXYZ_abc-123"));

        for invalid in [
            "",
            "artifact://",
            "artifact://art_",
            "artifact://other_0001",
            "artifact://art_../etc/passwd",
            "artifact://art_0001/extra",
            "artifact://art_0001?offset=1",
            "artifact://art_0001#frag",
            "artifact://art_0001.txt",
            "ARTIFACT://art_0001",
            " artifact://art_0001",
            "artifact://art_0001 ",
            "file://art_0001",
        ] {
            assert!(
                !is_valid_artifact_uri(invalid),
                "expected `{invalid}` to be rejected"
            );
        }
    }

    #[test]
    fn normalizer_allows_only_read_with_valid_artifact_uri_and_fails_closed_otherwise() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = NormalizeContext::for_workspace(tmp.path().to_path_buf());
        let normalizer = DefaultActionNormalizer::new();

        for tool_name in ["read", "file_read"] {
            let action =
                normalizer.normalize(tool_name, &json!({ "path": "artifact://art_0001" }), &ctx);
            assert_eq!(
                action,
                ToolAction::FileRead {
                    raw_path: "artifact://art_0001".to_owned(),
                    canonical_path: PathBuf::from("artifact://art_0001"),
                    in_workspace: true,
                    is_sensitive: false,
                    resolved: true,
                }
            );
        }

        for (tool_name, uri) in [
            ("grep", "artifact://art_0001"),
            ("find", "artifact://art_0001"),
            ("ls", "artifact://art_0001"),
            ("read", "artifact://"),
            ("read", "artifact://art_"),
            ("read", "artifact://art_../etc/passwd"),
            ("read", "artifact://art_0001/extra"),
            ("read", "ARTIFACT://art_0001"),
        ] {
            let action = normalizer.normalize(tool_name, &json!({ "path": uri }), &ctx);
            assert_eq!(
                action,
                ToolAction::FileRead {
                    raw_path: uri.to_owned(),
                    canonical_path: PathBuf::from(uri),
                    in_workspace: false,
                    is_sensitive: true,
                    resolved: false,
                },
                "tool={tool_name} uri={uri}"
            );
        }

        for (tool_name, expected_op) in [
            ("write", WriteOpKind::Create),
            ("edit", WriteOpKind::Edit),
            ("file_write", WriteOpKind::Create),
        ] {
            let action =
                normalizer.normalize(tool_name, &json!({ "path": "artifact://art_0001" }), &ctx);
            assert_eq!(
                action,
                ToolAction::FileWrite {
                    raw_path: "artifact://art_0001".to_owned(),
                    canonical_path: PathBuf::from("artifact://art_0001"),
                    in_workspace: false,
                    is_sensitive: true,
                    resolved: false,
                    op_kind: expected_op,
                },
                "tool={tool_name}"
            );
        }
    }
}
