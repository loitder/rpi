//! UI/protocol-decoupled [`ApprovalTransport`] trait, [`HeadlessTransport`], and ACP adapter.

use crate::{
    broker::types::{ApprovalOption, BrokerApprovalRequest, BrokerApprovalResponse},
    error::TransportError,
    model::ToolAction,
};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc};

/// Boxed `Send` future returned by [`ApprovalTransport::request_approval`].
pub type BoxApprovalFuture<'a> =
    Pin<Box<dyn Future<Output = Result<BrokerApprovalResponse, TransportError>> + Send + 'a>>;

/// Generic boxed `Send` future used by SDK callback traits such as [`CanUseToolCallback`].
pub type TransportFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Async, UI-independent approval channel used by [`crate::ApprovalBroker`].
pub trait ApprovalTransport: Send + Sync {
    /// Presents `req` to a user, IDE, ACP peer, or automated callback and returns their decision.
    fn request_approval<'a>(&'a self, req: BrokerApprovalRequest) -> BoxApprovalFuture<'a>;

    /// Returns `true` when this transport fails closed without prompting a human or SDK callback.
    ///
    /// Used by [`crate::ApprovalBroker`] to fail closed when a `PermissionRequest` hook faults in
    /// headless environments.
    fn is_headless(&self) -> bool {
        false
    }
}

/// Fail-closed transport for headless, CI, or non-interactive environments.
///
/// Immediately returns [`BrokerApprovalResponse::DenyOnce`] without waiting on stdin or UI.
#[derive(Debug, Clone, Copy, Default)]
pub struct HeadlessTransport;

impl HeadlessTransport {
    /// Creates a new [`HeadlessTransport`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl ApprovalTransport for HeadlessTransport {
    fn request_approval<'a>(&'a self, _req: BrokerApprovalRequest) -> BoxApprovalFuture<'a> {
        Box::pin(async {
            Ok(BrokerApprovalResponse::DenyOnce {
                feedback: Some(
                    "headless mode: approval required but no interactive transport is available"
                        .to_owned(),
                ),
            })
        })
    }

    fn is_headless(&self) -> bool {
        true
    }
}

/// Object-safe programmatic approval callback for Headless, CI, and embedded Rust SDK callers.
pub trait CanUseToolCallback: Send + Sync {
    /// Inspects `req` and programmatically returns a [`BrokerApprovalResponse`].
    fn can_use_tool<'a>(
        &'a self,
        req: &'a BrokerApprovalRequest,
    ) -> TransportFuture<'a, BrokerApprovalResponse>;
}

/// Ergonomic async closure adapter implementing [`CanUseToolCallback`].
pub struct FnCanUseTool<F>(F);

impl<F> std::fmt::Debug for FnCanUseTool<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FnCanUseTool").finish_non_exhaustive()
    }
}

impl<F, Fut> FnCanUseTool<F>
where
    F: Fn(BrokerApprovalRequest) -> Fut + Send + Sync,
    Fut: Future<Output = BrokerApprovalResponse> + Send + 'static,
{
    /// Wraps an async closure as a [`CanUseToolCallback`].
    #[must_use]
    pub const fn new(callback: F) -> Self {
        Self(callback)
    }
}

impl<F, Fut> CanUseToolCallback for FnCanUseTool<F>
where
    F: Fn(BrokerApprovalRequest) -> Fut + Send + Sync,
    Fut: Future<Output = BrokerApprovalResponse> + Send + 'static,
{
    fn can_use_tool<'a>(
        &'a self,
        req: &'a BrokerApprovalRequest,
    ) -> TransportFuture<'a, BrokerApprovalResponse> {
        let owned = req.clone();
        Box::pin((self.0)(owned))
    }
}

/// [`ApprovalTransport`] adapter delegating every [`BrokerApprovalRequest`] to a
/// [`CanUseToolCallback`].
pub struct SdkApprovalTransport {
    callback: Arc<dyn CanUseToolCallback>,
}

impl std::fmt::Debug for SdkApprovalTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkApprovalTransport")
            .finish_non_exhaustive()
    }
}

impl SdkApprovalTransport {
    /// Wraps a trait-object [`CanUseToolCallback`] as an [`ApprovalTransport`].
    #[must_use]
    pub fn new(callback: Arc<dyn CanUseToolCallback>) -> Self {
        Self { callback }
    }

    /// Wraps an async closure as an [`SdkApprovalTransport`].
    #[must_use]
    pub fn from_fn<F, Fut>(callback: F) -> Self
    where
        F: Fn(BrokerApprovalRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = BrokerApprovalResponse> + Send + 'static,
    {
        Self {
            callback: Arc::new(FnCanUseTool::new(callback)),
        }
    }
}

impl ApprovalTransport for SdkApprovalTransport {
    fn request_approval<'a>(&'a self, req: BrokerApprovalRequest) -> BoxApprovalFuture<'a> {
        Box::pin(async move { Ok(self.callback.can_use_tool(&req).await) })
    }
}

/// Boxed `Send` future returned by [`AcpRpcSender::send_request`].
pub type BoxAcpFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Value, TransportError>> + Send + 'a>>;

/// Low-level JSON-RPC 2.0 sender for Agent Client Protocol (`session/request_permission`).
pub trait AcpRpcSender: Send + Sync {
    /// Dispatches a JSON-RPC 2.0 `session/request_permission` request and returns the raw JSON-RPC response.
    fn send_request<'a>(&'a self, request: Value) -> BoxAcpFuture<'a>;
}

impl<F, Fut> AcpRpcSender for F
where
    F: Fn(Value) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Value, TransportError>> + Send + 'static,
{
    fn send_request<'a>(&'a self, request: Value) -> BoxAcpFuture<'a> {
        Box::pin((self)(request))
    }
}

/// Agent Client Protocol (ACP) `session/request_permission` adapter implementing [`ApprovalTransport`].
pub struct AcpApprovalAdapter {
    sender: Arc<dyn AcpRpcSender>,
}

impl std::fmt::Debug for AcpApprovalAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpApprovalAdapter").finish_non_exhaustive()
    }
}

impl AcpApprovalAdapter {
    /// Wraps an [`AcpRpcSender`] implementation as an [`ApprovalTransport`].
    #[must_use]
    pub fn new(sender: Arc<dyn AcpRpcSender>) -> Self {
        Self { sender }
    }

    /// Wraps an async closure dispatching JSON-RPC 2.0 payloads as an [`ApprovalTransport`].
    #[must_use]
    pub fn from_fn<F, Fut>(sender: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, TransportError>> + Send + 'static,
    {
        Self {
            sender: Arc::new(sender),
        }
    }

    /// Converts a [`BrokerApprovalRequest`] into an ACP JSON-RPC 2.0 `session/request_permission` request.
    #[must_use]
    pub fn to_acp_request(req: &BrokerApprovalRequest) -> Value {
        let mut options = Vec::new();
        let mut has_allow_once = false;
        let mut has_allow_always = false;
        let mut has_reject_once = false;
        let mut has_reject_always = false;

        for opt in &req.allowed_options {
            match opt {
                ApprovalOption::AllowOnce if !has_allow_once => {
                    has_allow_once = true;
                    options.push(json!({
                        "optionId": "allow_once",
                        "name": "Allow once",
                        "kind": "allow_once",
                    }));
                }
                ApprovalOption::AllowAlways { rule, .. } if !has_allow_always => {
                    has_allow_always = true;
                    options.push(json!({
                        "optionId": "allow_always",
                        "name": format!("Allow always ({})", rule.id),
                        "kind": "allow_always",
                    }));
                }
                ApprovalOption::DenyOnce if !has_reject_once => {
                    has_reject_once = true;
                    options.push(json!({
                        "optionId": "reject_once",
                        "name": "Reject once",
                        "kind": "reject_once",
                    }));
                }
                ApprovalOption::DenyAlways { rule, .. } if !has_reject_always => {
                    has_reject_always = true;
                    options.push(json!({
                        "optionId": "reject_always",
                        "name": format!("Reject always ({})", rule.id),
                        "kind": "reject_always",
                    }));
                }
                _ => {}
            }
        }

        if !has_allow_once {
            options.insert(
                0,
                json!({
                    "optionId": "allow_once",
                    "name": "Allow once",
                    "kind": "allow_once",
                }),
            );
        }
        if !has_reject_once {
            options.push(json!({
                "optionId": "reject_once",
                "name": "Reject once",
                "kind": "reject_once",
            }));
        }

        let (tool_kind, raw_input, locations) = match &req.action {
            ToolAction::FileRead {
                canonical_path,
                raw_path,
                ..
            } => (
                "read",
                json!({ "path": raw_path }),
                vec![json!({ "path": canonical_path.display().to_string() })],
            ),
            ToolAction::FileWrite {
                canonical_path,
                raw_path,
                ..
            } => (
                "edit",
                json!({ "path": raw_path }),
                vec![json!({ "path": canonical_path.display().to_string() })],
            ),
            ToolAction::ShellExec {
                raw_command, cwd, ..
            } => (
                "execute",
                json!({ "command": raw_command, "cwd": cwd.display().to_string() }),
                Vec::new(),
            ),
            ToolAction::NetworkFetch { url, method, .. } => {
                ("fetch", json!({ "url": url, "method": method }), Vec::new())
            }
            ToolAction::McpCall {
                server_name,
                tool_name,
                args_json,
                ..
            } => (
                "other",
                json!({ "server": server_name, "tool": tool_name, "arguments": args_json }),
                Vec::new(),
            ),
            ToolAction::GenericTool {
                tool_name,
                args_json,
            } => (
                "other",
                json!({ "tool": tool_name, "arguments": args_json }),
                Vec::new(),
            ),
        };

        let title = match &req.ui_summary.agent_label {
            Some(label) => format!("{label} {}", req.ui_summary.title),
            None => req.ui_summary.title.clone(),
        };

        json!({
            "jsonrpc": "2.0",
            "id": req.request_id.to_string(),
            "method": "session/request_permission",
            "params": {
                "sessionId": req.session_id,
                "toolCall": {
                    "toolCallId": req.request_id.to_string(),
                    "title": title,
                    "kind": tool_kind,
                    "rawInput": raw_input,
                    "locations": locations,
                },
                "options": options,
                "meta": {
                    "agentId": req.agent_id,
                    "riskLevel": req.ui_summary.risk_level.as_str(),
                    "riskBadges": req.ui_summary.risk_badges,
                    "reason": req.ui_summary.reason,
                }
            }
        })
    }

    /// Parses an ACP JSON-RPC 2.0 `session/request_permission` response into a [`BrokerApprovalResponse`].
    ///
    /// Strictly enforces fail-closed invariants:
    /// - `"allow_always"` is rejected with [`TransportError::Protocol`] if the request did not allow `AllowAlways`.
    /// - `"cancelled"` or JSON-RPC errors never allow execution.
    /// - `"reject_once"` and `"reject_always"` map to denial responses.
    pub fn from_acp_response(
        req: &BrokerApprovalRequest,
        resp: &Value,
    ) -> Result<BrokerApprovalResponse, TransportError> {
        if let Some(error) = resp.get("error") {
            return Err(TransportError::Protocol(format!(
                "ACP permission request returned JSON-RPC error: {error}"
            )));
        }

        let result = resp.get("result").unwrap_or(resp);
        let outcome = result.get("outcome");

        let feedback = result
            .get("feedback")
            .or_else(|| outcome.and_then(|o| o.get("feedback")))
            .or_else(|| result.get("reason"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        // Standard ACP response: `result.outcome = { "outcome": "cancelled" }` or
        // `result.outcome = { "outcome": "selected", "optionId": "allow_once" }`.
        if let Some(outcome_obj) = outcome.and_then(Value::as_object) {
            match outcome_obj.get("outcome").and_then(Value::as_str) {
                Some("cancelled") => {
                    return Ok(BrokerApprovalResponse::DenyOnce {
                        feedback: feedback.or_else(|| Some("cancelled by ACP client".to_owned())),
                    });
                }
                Some("selected") => {
                    let option_id = outcome_obj
                        .get("optionId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            TransportError::Protocol(
                                "ACP selected outcome missing `optionId`".to_owned(),
                            )
                        })?;
                    return map_acp_option_id(req, option_id, feedback);
                }
                Some(other) => {
                    return Err(TransportError::Protocol(format!(
                        "unsupported ACP outcome `{other}`"
                    )));
                }
                None => {}
            }
        }

        // Also accept flat `result.optionId` or `result.decision` for simple JSON-RPC peers.
        if let Some(option_id) = result
            .get("optionId")
            .or_else(|| result.get("decision"))
            .and_then(Value::as_str)
        {
            return map_acp_option_id(req, option_id, feedback);
        }

        Err(TransportError::Protocol(
            "missing recognizable ACP permission outcome in response".to_owned(),
        ))
    }
}

fn map_acp_option_id(
    req: &BrokerApprovalRequest,
    option_id: &str,
    feedback: Option<String>,
) -> Result<BrokerApprovalResponse, TransportError> {
    match option_id {
        "allow_once" => Ok(BrokerApprovalResponse::AllowOnce),
        "allow_always" => {
            let Some(ApprovalOption::AllowAlways { rule, scope }) = req
                .allowed_options
                .iter()
                .find(|opt| matches!(opt, ApprovalOption::AllowAlways { .. }))
                .cloned()
            else {
                return Err(TransportError::Protocol(
                    "ACP response selected `allow_always`, which is not permitted for this request"
                        .to_owned(),
                ));
            };
            Ok(BrokerApprovalResponse::AllowAlways { rule, scope })
        }
        "reject_once" => Ok(BrokerApprovalResponse::DenyOnce { feedback }),
        "reject_always" => {
            if let Some(ApprovalOption::DenyAlways { rule, scope }) = req
                .allowed_options
                .iter()
                .find(|opt| matches!(opt, ApprovalOption::DenyAlways { .. }))
                .cloned()
            {
                Ok(BrokerApprovalResponse::DenyAlways { rule, scope })
            } else {
                Ok(BrokerApprovalResponse::DenyOnce {
                    feedback: feedback
                        .or_else(|| Some("rejected via ACP reject_always".to_owned())),
                })
            }
        }
        other => Err(TransportError::Protocol(format!(
            "unknown ACP permission optionId `{other}`"
        ))),
    }
}

impl ApprovalTransport for AcpApprovalAdapter {
    fn request_approval<'a>(&'a self, req: BrokerApprovalRequest) -> BoxApprovalFuture<'a> {
        Box::pin(async move {
            let payload = Self::to_acp_request(&req);
            let response = self.sender.send_request(payload).await?;
            Self::from_acp_response(&req, &response)
        })
    }
}
