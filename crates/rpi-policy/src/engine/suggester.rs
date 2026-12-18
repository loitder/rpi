//! Safe rule suggestion engine (`RuleSuggester`) with No-Wildcard-Persist protection.

use crate::model::{
    EvaluationResult, ParseStatus, ParsedCommand, PersistScope, PolicyDecision, RuleDraft,
    ServerTrust, ToolAction,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// One interactive approval option offered to the user for a pending tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalOption {
    /// Allow only this single tool invocation.
    AllowOnce,
    /// Allow matching actions for the remainder of the current session.
    AllowSession {
        /// Rule draft to install into [`crate::SessionRuleStore`].
        rule: RuleDraft,
    },
    /// Persist a matching allow rule to disk (`$RPI_HOME/workspaces.toml` or `$RPI_HOME/config.toml`).
    AllowAlways {
        /// Rule draft to persist atomically.
        rule: RuleDraft,
        /// Target persistence tier.
        scope: PersistScope,
    },
    /// Deny this invocation and optionally steer the agent with feedback.
    DenyOnce,
    /// Persist a matching deny rule to disk.
    DenyAlways {
        /// Rule draft to persist atomically.
        rule: RuleDraft,
        /// Target persistence tier.
        scope: PersistScope,
    },
}

/// Commands prohibited from generating broad prefix-based `AllowAlways` persistence rules.
///
/// Checked by command basename across every subcommand in a compound shell AST so invocations
/// such as `/bin/rm`, `/usr/bin/python3`, or `echo ok && rm -rf ./tmp` can never produce a
/// wildcard persistent allow rule.
pub const NO_WILDCARD_PERSIST_BLACKLIST: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "python", "python3", "node", "ruby", "perl", "php", "lua",
    "rm", "mv", "chmod", "chown", "sudo", "su", "dd", "mkfs", "curl", "wget", "nc", "ssh", "scp",
    "docker", "podman", "eval", "xargs",
];

/// Multi-level CLI tools eligible for safe 2-to-3 static subcommand prefix extraction.
pub const SAFE_SUBCOMMAND_TOOLS: &[&str] = &[
    "git", "cargo", "npm", "pnpm", "yarn", "go", "pytest", "make", "gh", "kubectl",
];

/// Result of [`RuleSuggester::suggest`] guiding approval UI options and rule persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedApproval {
    /// Optional safe [`RuleDraft`] proposed for session or local persistence.
    pub suggested_rule: Option<RuleDraft>,
    /// Exhaustive list of permitted [`ApprovalOption`] choices for this action.
    pub allowed_options: Vec<ApprovalOption>,
    /// `true` when suggesting a switch to [`crate::PermissionMode::Auto`] is helpful.
    pub suggest_accept_edits: bool,
}

/// Stateless rule extractor that crafts safe approval options while preventing dangerous
/// wildcard persistence.
#[derive(Debug, Clone, Copy, Default)]
pub struct RuleSuggester;

impl RuleSuggester {
    /// Suggests safe approval options and an optional persistent/session rule draft for `action`.
    #[must_use]
    pub fn suggest(action: &ToolAction, evaluation: &EvaluationResult) -> SuggestedApproval {
        Self::suggest_in_workspace(action, evaluation, None)
    }

    /// Suggests safe approval options using an optional `workspace_root` to compute clean
    /// workspace-relative directory globs for file edits.
    #[must_use]
    pub fn suggest_in_workspace(
        action: &ToolAction,
        evaluation: &EvaluationResult,
        workspace_root: Option<&Path>,
    ) -> SuggestedApproval {
        let mandatory_ask =
            evaluation.decision == PolicyDecision::Ask && evaluation.matched_rule.is_some();

        let (allow_draft, can_allow_always, suggest_accept_edits, deny_draft) = match action {
            ToolAction::ShellExec {
                subcommands,
                synthetic_writes,
                parse_status,
                ..
            } => suggest_for_shell(
                subcommands,
                synthetic_writes,
                parse_status,
                &evaluation.sub_results,
            ),
            ToolAction::FileWrite {
                raw_path,
                canonical_path,
                in_workspace,
                is_sensitive,
                resolved,
                ..
            } => suggest_for_file_write(
                raw_path,
                canonical_path,
                *in_workspace,
                *is_sensitive,
                *resolved,
                evaluation.suggested_rule.as_ref(),
                workspace_root,
            ),
            ToolAction::FileRead {
                canonical_path,
                is_sensitive,
                resolved,
                ..
            } => {
                let deny_draft = if *resolved {
                    let path_str = canonical_path.to_string_lossy().replace('\\', "/");
                    Some(RuleDraft {
                        id: format!("deny-read-{}", sanitize_id(&path_str)),
                        effect: PolicyDecision::Deny,
                        tool: Some("file_read".to_owned()),
                        command_prefix: Vec::new(),
                        path_glob: vec![path_str],
                        mcp_server: None,
                        mcp_tool: None,
                        reason: Some("deny reading this path".to_owned()),
                    })
                } else {
                    None
                };
                let allow_draft = if *resolved && !is_sensitive {
                    let path_str = canonical_path.to_string_lossy().replace('\\', "/");
                    Some(RuleDraft {
                        id: format!("allow-read-{}", sanitize_id(&path_str)),
                        effect: PolicyDecision::Allow,
                        tool: Some("file_read".to_owned()),
                        command_prefix: Vec::new(),
                        path_glob: vec![path_str],
                        mcp_server: None,
                        mcp_tool: None,
                        reason: Some("allow reading approved path".to_owned()),
                    })
                } else {
                    None
                };
                (allow_draft, false, false, deny_draft)
            }
            ToolAction::McpCall {
                server_name,
                tool_name,
                server_trust,
                ..
            } => {
                let allow_draft =
                    matches!(server_trust, ServerTrust::BuiltIn | ServerTrust::Trusted).then(
                        || RuleDraft {
                            id: format!(
                                "allow-mcp-{}-{}",
                                sanitize_id(server_name),
                                sanitize_id(tool_name)
                            ),
                            effect: PolicyDecision::Allow,
                            tool: None,
                            command_prefix: Vec::new(),
                            path_glob: Vec::new(),
                            mcp_server: Some(server_name.clone()),
                            mcp_tool: Some(tool_name.clone()),
                            reason: Some(format!("allow MCP tool `{server_name}/{tool_name}`")),
                        },
                    );
                let deny_draft = Some(RuleDraft {
                    id: format!(
                        "deny-mcp-{}-{}",
                        sanitize_id(server_name),
                        sanitize_id(tool_name)
                    ),
                    effect: PolicyDecision::Deny,
                    tool: None,
                    command_prefix: Vec::new(),
                    path_glob: Vec::new(),
                    mcp_server: Some(server_name.clone()),
                    mcp_tool: Some(tool_name.clone()),
                    reason: Some(format!("deny MCP tool `{server_name}/{tool_name}`")),
                });
                let can_persist = allow_draft.is_some();
                (allow_draft, can_persist, false, deny_draft)
            }
            ToolAction::NetworkFetch { .. } | ToolAction::GenericTool { .. } => {
                (None, false, false, None)
            }
        };

        let mut allowed_options = vec![ApprovalOption::AllowOnce];
        let effective_suggested = if mandatory_ask { None } else { allow_draft };

        if let Some(draft) = &effective_suggested {
            allowed_options.push(ApprovalOption::AllowSession {
                rule: draft.clone(),
            });
            if can_allow_always {
                allowed_options.push(ApprovalOption::AllowAlways {
                    rule: draft.clone(),
                    scope: PersistScope::WorkspaceLocal,
                });
            }
        }

        allowed_options.push(ApprovalOption::DenyOnce);
        if let Some(deny) = deny_draft {
            allowed_options.push(ApprovalOption::DenyAlways {
                rule: deny,
                scope: PersistScope::WorkspaceLocal,
            });
        }

        SuggestedApproval {
            suggested_rule: effective_suggested,
            allowed_options,
            suggest_accept_edits: !mandatory_ask && suggest_accept_edits,
        }
    }

    /// Returns `true` if the command basename appears on the No-Wildcard-Persist blacklist.
    #[must_use]
    pub fn is_blacklisted_command(command: &str) -> bool {
        let base = command_basename(command);
        NO_WILDCARD_PERSIST_BLACKLIST.contains(&base.as_str())
    }
}

fn suggest_for_shell(
    subcommands: &[ParsedCommand],
    synthetic_writes: &[ToolAction],
    parse_status: &ParseStatus,
    sub_results: &[EvaluationResult],
) -> (Option<RuleDraft>, bool, bool, Option<RuleDraft>) {
    // Check deny draft for single exact subcommand if feasible.
    let deny_draft = if subcommands.len() == 1
        && matches!(parse_status, ParseStatus::Exact)
        && let Some(first) = subcommands[0].argv.first()
    {
        let mut prefix = vec![first.clone()];
        if let Some(second) = subcommands[0].argv.get(1)
            && is_static_subcommand_token(second)
        {
            prefix.push(second.clone());
        }
        Some(RuleDraft {
            id: format!("deny-shell-{}", sanitize_id(&prefix.join("-"))),
            effect: PolicyDecision::Deny,
            tool: Some("shell_exec".to_owned()),
            command_prefix: vec![prefix],
            path_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: None,
            reason: Some("deny command prefix".to_owned()),
        })
    } else {
        None
    };

    // Fail-closed guards: ANY ambiguity, dangerous flag, synthetic redirection write,
    // or blacklisted subcommand disables prefix persistence.
    if matches!(parse_status, ParseStatus::Ambiguous { .. })
        || subcommands.is_empty()
        || !synthetic_writes.is_empty()
        || subcommands
            .iter()
            .any(|cmd| !cmd.dangerous_flags.is_empty())
        || subcommands.iter().any(subcommand_is_blacklisted)
    {
        return (None, false, false, deny_draft);
    }

    // For a single command, suggest its prefix; for a compound command where exactly one
    // subcommand triggered Ask (e.g. `cargo test && echo done`), suggest that subcommand's prefix.
    let target_subcmd = if subcommands.len() == 1 {
        &subcommands[0]
    } else {
        let asking: Vec<&ParsedCommand> = subcommands
            .iter()
            .zip(sub_results.iter())
            .filter(|(_, res)| res.decision == PolicyDecision::Ask)
            .map(|(cmd, _)| cmd)
            .collect();
        if asking.len() == 1 {
            asking[0]
        } else {
            return (None, false, false, deny_draft);
        }
    };

    let Some(prefix) = extract_safe_command_prefix(&target_subcmd.argv) else {
        return (None, false, false, deny_draft);
    };

    let draft = RuleDraft {
        id: format!("allow-shell-{}", sanitize_id(&prefix.join("-"))),
        effect: PolicyDecision::Allow,
        tool: Some("shell_exec".to_owned()),
        command_prefix: vec![prefix],
        path_glob: Vec::new(),
        mcp_server: None,
        mcp_tool: None,
        reason: Some("allow approved command prefix".to_owned()),
    };
    (Some(draft), true, false, deny_draft)
}

fn suggest_for_file_write(
    raw_path: &str,
    canonical_path: &Path,
    in_workspace: bool,
    is_sensitive: bool,
    resolved: bool,
    eval_suggested: Option<&RuleDraft>,
    workspace_root: Option<&Path>,
) -> (Option<RuleDraft>, bool, bool, Option<RuleDraft>) {
    let deny_draft = if resolved {
        let glob = workspace_relative_or_canonical(canonical_path, workspace_root);
        Some(RuleDraft {
            id: format!("deny-write-{}", sanitize_id(&glob)),
            effect: PolicyDecision::Deny,
            tool: Some("file_write".to_owned()),
            command_prefix: Vec::new(),
            path_glob: vec![glob],
            mcp_server: None,
            mcp_tool: None,
            reason: Some("deny writing to this path".to_owned()),
        })
    } else {
        None
    };

    if !resolved || !in_workspace || is_sensitive {
        return (None, false, false, deny_draft);
    }

    let glob = if let Some(existing) = eval_suggested.and_then(|d| d.path_glob.first()) {
        existing.clone()
    } else {
        derive_directory_glob(raw_path, canonical_path, workspace_root)
    };

    let draft = RuleDraft {
        id: format!("allow-write-{}", sanitize_id(&glob)),
        effect: PolicyDecision::Allow,
        tool: Some("file_write".to_owned()),
        command_prefix: Vec::new(),
        path_glob: vec![glob],
        mcp_server: None,
        mcp_tool: None,
        reason: Some("allow editing files in this directory".to_owned()),
    };

    // File writes in workspace offer directory AllowSession + AcceptEdits suggestion,
    // and safe local persistence if desired.
    (Some(draft), true, true, deny_draft)
}

fn derive_directory_glob(
    raw_path: &str,
    canonical_path: &Path,
    workspace_root: Option<&Path>,
) -> String {
    if let Some(root) = workspace_root
        && let Ok(rel) = canonical_path.strip_prefix(root)
    {
        return parent_dir_glob(rel);
    }

    let raw = Path::new(raw_path);
    if !raw_path.is_empty() && !raw.is_absolute() && !raw_path.contains("..") {
        return parent_dir_glob(raw);
    }

    parent_dir_glob(canonical_path)
}

fn parent_dir_glob(path: &Path) -> String {
    if let Some(parent) = path.parent() {
        let parent_str = parent.to_string_lossy().replace('\\', "/");
        let trimmed = parent_str.trim_end_matches('/');
        if !trimmed.is_empty() && trimmed != "." {
            return format!("{trimmed}/**");
        }
    }
    path.to_string_lossy().replace('\\', "/")
}

fn workspace_relative_or_canonical(canonical_path: &Path, workspace_root: Option<&Path>) -> String {
    if let Some(root) = workspace_root
        && let Ok(rel) = canonical_path.strip_prefix(root)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    canonical_path.to_string_lossy().replace('\\', "/")
}

fn subcommand_is_blacklisted(subcmd: &ParsedCommand) -> bool {
    let Some(first) = subcmd.argv.first() else {
        return true;
    };
    RuleSuggester::is_blacklisted_command(first)
}

fn command_basename(cmd: &str) -> String {
    Path::new(cmd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase()
}

fn extract_safe_command_prefix(argv: &[String]) -> Option<Vec<String>> {
    let first = argv.first()?;
    let base = command_basename(first);

    if NO_WILDCARD_PERSIST_BLACKLIST.contains(&base.as_str()) {
        return None;
    }

    if SAFE_SUBCOMMAND_TOOLS.contains(&base.as_str()) {
        let mut prefix = vec![first.clone()];
        match base.as_str() {
            "npm" | "pnpm" | "yarn" => {
                let sub = argv.get(1)?;
                if !is_static_subcommand_token(sub) {
                    return None;
                }
                prefix.push(sub.clone());
                if sub == "run" {
                    let script = argv.get(2)?;
                    if !is_static_subcommand_token(script) {
                        return None;
                    }
                    prefix.push(script.clone());
                }
                return Some(prefix);
            }
            "gh" | "kubectl" => {
                let sub = argv.get(1)?;
                if !is_static_subcommand_token(sub) {
                    return None;
                }
                prefix.push(sub.clone());
                if let Some(third) = argv.get(2)
                    && is_static_subcommand_token(third)
                {
                    prefix.push(third.clone());
                }
                return Some(prefix);
            }
            "pytest" => {
                if let Some(sub) = argv.get(1)
                    && is_static_subcommand_token(sub)
                {
                    prefix.push(sub.clone());
                }
                return Some(prefix);
            }
            // git, cargo, go, make
            _ => {
                let sub = argv.get(1)?;
                if !is_static_subcommand_token(sub) {
                    return None;
                }
                prefix.push(sub.clone());
                return Some(prefix);
            }
        }
    }

    // Non-blacklisted general command: require a safe 2-token static prefix or single benign command.
    let mut prefix = vec![first.clone()];
    if let Some(second) = argv.get(1)
        && is_static_subcommand_token(second)
    {
        prefix.push(second.clone());
    }
    Some(prefix)
}

fn is_static_subcommand_token(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') {
        return false;
    }
    // Reject paths, URLs, variable expansions, and KEY=VAL assignments.
    if token.contains('/')
        || token.contains('\\')
        || token.contains('.')
        || token.contains('=')
        || token.contains('$')
        || token.contains(':')
    {
        return false;
    }
    token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::PolicySnapshot,
        engine::{DefaultPolicyEngine, PolicyEngine, PolicyEvalInput},
        model::{PermissionMode, SandboxMode, WorkspaceTrust},
        normalizer::{ActionNormalizer, DefaultActionNormalizer, NormalizeContext},
    };
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn extracts_multi_token_prefixes_and_blocks_blacklisted_commands() {
        let dir = TempDir::new().unwrap();
        let snap = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Trusted);
        let norm = DefaultActionNormalizer::new();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        let engine = DefaultPolicyEngine::new();

        for (cmd, expected_prefix) in [
            ("cargo test -p rpi-policy", vec!["cargo", "test"]),
            ("cargo test && echo done", vec!["cargo", "test"]),
            ("npm run lint -- --fix", vec!["npm", "run", "lint"]),
            ("gh pr view 123", vec!["gh", "pr", "view"]),
            (
                "kubectl get pods -n default",
                vec!["kubectl", "get", "pods"],
            ),
        ] {
            let action = norm.normalize("bash", &json!({ "command": cmd }), &ctx);
            let eval = engine.evaluate(
                &snap,
                &PolicyEvalInput {
                    action: action.clone(),
                    mode: PermissionMode::Auto,
                    sandbox_mode: SandboxMode::default(),
                    sandbox_active: false,
                    session_rules: &[],
                },
            );
            let suggestion = RuleSuggester::suggest(&action, &eval);
            let draft = suggestion.suggested_rule.expect("should suggest prefix");
            let expected: Vec<String> = expected_prefix.into_iter().map(String::from).collect();
            assert_eq!(draft.command_prefix, vec![expected], "cmd={cmd}");
            assert!(
                suggestion
                    .allowed_options
                    .iter()
                    .any(|o| matches!(o, ApprovalOption::AllowAlways { .. })),
                "cmd={cmd}"
            );
        }

        for blocked in [
            "rm -rf ./tmp",
            "/bin/rm -rf ./tmp",
            "python3 -c 'print(1)'",
            "/usr/bin/python3 script.py",
            "curl https://example.com",
            "cargo test && rm -rf ./tmp",
            "git -c core.pager='sh -c id' diff",
        ] {
            let action = norm.normalize("bash", &json!({ "command": blocked }), &ctx);
            let eval = engine.evaluate(
                &snap,
                &PolicyEvalInput {
                    action: action.clone(),
                    mode: PermissionMode::Auto,
                    sandbox_mode: SandboxMode::default(),
                    sandbox_active: false,
                    session_rules: &[],
                },
            );
            let suggestion = RuleSuggester::suggest(&action, &eval);
            assert!(
                !suggestion
                    .allowed_options
                    .iter()
                    .any(|o| matches!(o, ApprovalOption::AllowAlways { .. })),
                "blacklisted/dangerous command `{blocked}` must not allow AllowAlways"
            );
        }
    }

    #[test]
    fn file_write_suggests_directory_glob_and_accept_edits() {
        let dir = TempDir::new().unwrap();
        let snap = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Trusted);
        let norm = DefaultActionNormalizer::new();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        let engine = DefaultPolicyEngine::new();

        let action = norm.normalize("write", &json!({ "path": "src/foo/bar.rs" }), &ctx);
        let eval = engine.evaluate(
            &snap,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        let suggestion = RuleSuggester::suggest(&action, &eval);
        assert!(suggestion.suggest_accept_edits);
        assert_eq!(
            suggestion.suggested_rule.unwrap().path_glob,
            vec!["src/foo/**"]
        );
    }
}
