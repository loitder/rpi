//! Concise, machine-readable risk badges surfaced alongside approval prompts.

use crate::model::{EvaluationResult, ParseStatus, PolicyDecision, ServerTrust, ToolAction};

/// Derives concise risk badges from a normalized [`ToolAction`] and its [`EvaluationResult`].
#[must_use]
pub fn compute_risk_badges(action: &ToolAction, evaluation: &EvaluationResult) -> Vec<String> {
    let mut badges = Vec::new();
    match action {
        ToolAction::FileRead {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        }
        | ToolAction::FileWrite {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                badges.push("unresolved_path".to_owned());
            }
            if *is_sensitive {
                badges.push("sensitive_path".to_owned());
            }
            if !in_workspace {
                badges.push("outside_workspace".to_owned());
            }
        }
        ToolAction::ShellExec {
            subcommands,
            synthetic_writes,
            parse_status,
            ..
        } => {
            if matches!(parse_status, ParseStatus::Ambiguous { .. }) {
                badges.push("ambiguous_shell".to_owned());
            }
            if subcommands.iter().any(|s| !s.dangerous_flags.is_empty()) {
                badges.push("dangerous_flags".to_owned());
            }
            if !synthetic_writes.is_empty() {
                badges.push("shell_redirection".to_owned());
            }
            if subcommands.len() > 1 {
                badges.push("compound_command".to_owned());
            }
        }
        ToolAction::NetworkFetch { .. } => {
            badges.push("network_access".to_owned());
        }
        ToolAction::McpCall {
            server_trust,
            annotations,
            ..
        } => {
            if matches!(server_trust, ServerTrust::Untrusted) {
                badges.push("[Untrusted MCP]".to_owned());
            }
            if annotations.destructive_hint {
                badges.push("[Destructive]".to_owned());
            }
            if annotations.open_world_hint {
                badges.push("[External Network]".to_owned());
            }
        }
        ToolAction::GenericTool { .. } => {}
    }

    if evaluation.matched_rule.is_some() && evaluation.decision == PolicyDecision::Ask {
        badges.push("mandatory_ask".to_owned());
    }
    badges
}
