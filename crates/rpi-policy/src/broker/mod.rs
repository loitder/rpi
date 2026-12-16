//! Phase 2 interactive approval orchestration (`approval-broker`): serialized queue with
//! Just-in-Time re-evaluation, session memory rules, transports (Headless & ACP), `ToolGuard`,
//! and monotonic subagent policy derivation.

#[allow(clippy::module_inception)]
mod broker;
mod session_store;
mod subagent;
mod transport;
mod types;

pub use broker::{ApprovalBroker, ToolGuard};
pub use session_store::{SessionRuleEntry, SessionRuleStore};
pub use subagent::{SubagentPolicyScope, SubagentProfile, derive_subagent_policy};
pub use transport::{
    AcpApprovalAdapter, AcpRpcSender, ApprovalTransport, BoxAcpFuture, BoxApprovalFuture,
    CanUseToolCallback, FnCanUseTool, HeadlessTransport, SdkApprovalTransport, TransportFuture,
};
pub use types::{
    ApprovalOption, ApprovalUiSummary, AuthorizeOutcome, BrokerApprovalKind, BrokerApprovalRequest,
    BrokerApprovalResponse, BrokerDecision, ToolCallContext, build_ui_summary, compute_risk_badges,
};
