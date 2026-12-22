//! TUI slash command parsing and pure [`rpi_client::Client`] execution.

use crate::{
    args::{PermissionModeArg, nonblank},
    connect,
    error::CliError,
    tui::SessionScope,
};
use clap::{CommandFactory, Parser, Subcommand};
use rpi_client::{Client, ListSessionsQuery, PageQuery, TreeItems};
use rpi_protocol::{
    ArchivedFilter, CheckoutRequest, CheckoutResponse, CompactSessionRequest,
    CompactSessionResponse, CreateSessionRequest, EnqueueInputRequest, ExpandSkillRequest,
    ForkSessionRequest, Input as ProtocolInput, InputDelivery, ItemId, ModelInfo,
    OpenSessionRequest, PermissionModeDto, PruneSessionRequest, PruneSessionResponse,
    ResourceEntry, RunId, Session, SessionContextView, SessionId, SessionPermissionsView,
    SessionTreeView, StartRunRequest, UpdateSessionPermissionsRequest, UpdateSessionRequest,
};

#[derive(Debug, Parser)]
#[command(name = "/", disable_help_flag = true, disable_help_subcommand = true)]
struct Schema {
    #[command(subcommand)]
    command: Slash,
}

#[derive(Debug, Subcommand)]
enum Slash {
    /// Create and switch to a new session
    New,
    /// Open the interactive session picker (`-g/--global`, `--exact-cwd`, `--all`, `-q/--query`)
    Sessions {
        /// Show sessions across all workspaces
        #[arg(short = 'g', long, conflicts_with = "exact_cwd")]
        global: bool,
        /// Match only exact current working directory instead of project root
        #[arg(long, conflicts_with = "global")]
        exact_cwd: bool,
        /// Include archived sessions
        #[arg(long)]
        all: bool,
        /// Optional substring search query
        #[arg(short = 'q', long, value_parser = nonblank)]
        query: Option<String>,
    },
    /// Switch to an existing session by ID or unique prefix
    Resume {
        #[arg(value_parser = nonblank)]
        session: String,
    },
    /// Fork the current session (optionally from ITEM_ID) and switch to the fork
    Fork { item: Option<ItemId> },
    /// List available model profiles
    Models,
    /// Switch the current session's model profile (while idle)
    Model {
        #[arg(value_parser = nonblank)]
        id: String,
    },
    /// Show the authoritative session snapshot
    Status,
    /// Cancel the active run and wait for cleanup
    Cancel,
    /// Queue text after the active run
    FollowUp {
        #[arg(value_parser = nonblank, allow_hyphen_values = true)]
        text: String,
    },
    /// Show committed history and branches
    Tree,
    /// Check out ITEM (or root) as the active branch head
    Checkout { item: String },
    /// Inspect compiled model context budget, cache hit rate, breakdown, and node dispositions
    Context,
    /// Prune historical tool outputs outside the recent protection window while idle
    Prune {
        /// Optional override for the recent thermal protection window in tokens
        protect_recent_tokens: Option<u64>,
    },
    /// Summarize older conversation history into an anchored compaction checkpoint
    Compact {
        /// Retain verbatim history starting at ITEM_ID
        #[arg(long = "keep", value_name = "ITEM_ID")]
        keep: Option<ItemId>,
        /// Optional focus instructions for automatic summarization
        #[arg(value_parser = nonblank, allow_hyphen_values = true)]
        instructions: Option<String>,
    },
    /// List available workspace skills
    Skills,
    /// Expand and submit a skill with optional arguments
    Skill {
        name: String,
        #[arg(default_value = "", allow_hyphen_values = true)]
        arguments: String,
    },
    /// Inspect or manage live session permissions, mode, and grants
    Permissions {
        #[command(subcommand)]
        action: Option<PermissionsSubcommand>,
    },
    /// Show available commands
    Help,
    /// Exit the TUI
    #[command(alias = "quit")]
    Exit,
}

#[derive(Debug, Subcommand)]
enum PermissionsSubcommand {
    /// Hot-switch the live session permission mode
    Mode {
        #[arg(value_enum)]
        mode: PermissionModeArg,
    },
    /// Revoke one live session grant by ID
    Revoke {
        #[arg(value_parser = nonblank)]
        grant_id: String,
    },
    /// Clear all live session grants
    Clear,
}

#[derive(Debug)]
pub(crate) struct Input(InputKind);

#[derive(Debug)]
enum InputKind {
    Prompt(String),
    Slash(Slash),
}

impl Input {
    pub(crate) fn parse(line: &str) -> anyhow::Result<Self> {
        let Some(line) = line.strip_prefix('/') else {
            return Ok(Self(InputKind::Prompt(
                nonblank(line).map_err(CliError::invalid_input)?,
            )));
        };
        let (verb, rest) = field(line);
        let mut argv = vec!["/", verb];
        // Only the fixed positional fields are tokenized. The final text is opaque,
        // including quotes, indentation, newlines and trailing whitespace.
        match verb {
            "follow-up" => {
                if !rest.is_empty() {
                    argv.push(rest);
                }
            }
            "compact" => {
                let trimmed = rest.trim_start();
                if let Some(after_eq) = trimmed.strip_prefix("--keep=") {
                    let (item_tok, tail) = field(after_eq);
                    argv.push("--keep");
                    if !item_tok.is_empty() {
                        argv.push(item_tok);
                    }
                    if !tail.trim().is_empty() {
                        argv.push(tail);
                    }
                } else if trimmed == "--keep"
                    || trimmed
                        .strip_prefix("--keep")
                        .is_some_and(|s| s.starts_with(char::is_whitespace))
                {
                    let (_, after_flag) = field(trimmed);
                    let (item_tok, tail) = field(after_flag.trim_start());
                    argv.push("--keep");
                    if !item_tok.is_empty() {
                        argv.push(item_tok);
                    }
                    if !tail.trim().is_empty() {
                        argv.push(tail);
                    }
                } else if !rest.trim().is_empty() {
                    argv.push(rest);
                }
            }
            "skill" => {
                let (first, tail) = field(rest.trim_start());
                if !first.is_empty() {
                    argv.push(first);
                }
                if !tail.is_empty() {
                    argv.push(tail);
                }
            }
            _ => argv.extend(rest.split_whitespace()),
        }
        Ok(Self(InputKind::Slash(
            Schema::try_parse_from(argv)?.command,
        )))
    }

    pub(crate) fn exits(&self) -> bool {
        matches!(self.0, InputKind::Slash(Slash::Exit))
    }

    pub(crate) fn cancels(&self) -> bool {
        matches!(self.0, InputKind::Slash(Slash::Cancel))
    }
}

fn field(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace).unwrap_or((text, ""))
}

pub(crate) enum Outcome {
    ApprovalResponded,
    Started,
    Steering,
    Queued,
    Cancelled,
    Switched(Box<Session>),
    SessionUpdated(Box<Session>),
    SessionDeleted(SessionId),
    Snapshot(Box<Session>),
    SessionsPanel {
        sessions: Vec<Session>,
        scope: SessionScope,
        include_archived: bool,
        query: Option<String>,
    },
    Models(Vec<ModelInfo>),
    CheckedOut(CheckoutResponse),
    Tree(SessionTreeView),
    Context(Box<SessionContextView>),
    Pruned(PruneSessionResponse),
    Compacted(Box<CompactSessionResponse>),
    Skills(Vec<ResourceEntry>),
    PermissionsPanel(Box<SessionPermissionsView>),
    PermissionsUpdated(Box<SessionPermissionsView>),
    GrantsRevoked {
        grant_id: Option<String>,
        revoked_count: usize,
    },
    Help(String),
    ExitRequested,
}

/// Context passed when executing a TUI command against the control plane.
#[derive(Clone)]
pub(crate) struct CommandContext {
    pub client: Client,
    pub session_id: SessionId,
    pub active_run_id: Option<RunId>,
    pub default_cwd: String,
    pub default_model_id: Option<String>,
}

pub(crate) async fn execute(ctx: CommandContext, input: Input) -> anyhow::Result<Outcome> {
    let command = match input.0 {
        InputKind::Prompt(text) => return submit(&ctx, text).await,
        InputKind::Slash(command) => command,
    };
    Ok(match command {
        Slash::Exit => Outcome::ExitRequested,
        Slash::Help => Outcome::Help(Schema::command().render_long_help().to_string()),
        Slash::Status => {
            Outcome::Snapshot(Box::new(ctx.client.get_session(&ctx.session_id).await?))
        }
        Slash::Sessions {
            global,
            exact_cwd,
            all,
            query: text_query,
        } => {
            let scope = if global {
                SessionScope::Global
            } else if exact_cwd {
                SessionScope::ExactCwd
            } else {
                SessionScope::Project
            };
            let archived = if all {
                ArchivedFilter::All
            } else {
                ArchivedFilter::False
            };
            let mut query = ListSessionsQuery::new().with_archived(archived);
            match scope {
                SessionScope::Project => {
                    query = query.with_project_cwd(ctx.default_cwd.clone());
                }
                SessionScope::ExactCwd => {
                    query = query.with_cwd(ctx.default_cwd.clone());
                }
                SessionScope::Global => {}
            }
            if let Some(ref q) = text_query {
                query = query.with_query(q.clone());
            }
            let page = ctx.client.list_sessions(query).await?;
            Outcome::SessionsPanel {
                sessions: page.data,
                scope,
                include_archived: all,
                query: text_query,
            }
        }
        Slash::Models => {
            let page = ctx.client.list_models(PageQuery::new()).await?;
            Outcome::Models(page.data)
        }
        Slash::Model { id } => {
            let updated = ctx
                .client
                .update_session(
                    &ctx.session_id,
                    UpdateSessionRequest {
                        model_id: Some(id),
                        ..UpdateSessionRequest::default()
                    },
                )
                .await?;
            Outcome::SessionUpdated(Box::new(updated))
        }
        Slash::Cancel => {
            let run_id = active_run(&ctx)?;
            ctx.client.cancel_run(&ctx.session_id, &run_id).await?;
            Outcome::Cancelled
        }
        Slash::FollowUp { text } => {
            let run_id = active_run(&ctx)?;
            ctx.client
                .enqueue_input(
                    &ctx.session_id,
                    &run_id,
                    EnqueueInputRequest {
                        delivery: InputDelivery::FollowUp,
                        input: ProtocolInput::text(text),
                    },
                )
                .await?;
            Outcome::Queued
        }
        Slash::New => {
            let created = ctx
                .client
                .create_session(CreateSessionRequest {
                    cwd: Some(ctx.default_cwd),
                    model_id: ctx.default_model_id,
                    ..CreateSessionRequest::default()
                })
                .await?;
            Outcome::Switched(Box::new(created))
        }
        Slash::Resume { session } => {
            let session_id = connect::resolve_session_id(&ctx.client, &session).await?;
            let opened = ctx
                .client
                .open_session(&session_id, OpenSessionRequest::default())
                .await?;
            Outcome::Switched(Box::new(opened.session))
        }
        Slash::Fork { item } => {
            let forked = ctx
                .client
                .fork_session(
                    &ctx.session_id,
                    ForkSessionRequest {
                        from_item_id: item,
                        title: None,
                        metadata: None,
                    },
                )
                .await?;
            let opened = ctx
                .client
                .open_session(&forked.id, OpenSessionRequest::default())
                .await?;
            Outcome::Switched(Box::new(opened.session))
        }
        Slash::Tree => Outcome::Tree(
            ctx.client
                .session_tree(&ctx.session_id, TreeItems::Omit)
                .await?,
        ),
        Slash::Checkout { item } => {
            let item_id = if item == "root" {
                None
            } else {
                Some(item.parse()?)
            };
            let resp = ctx
                .client
                .checkout_session(&ctx.session_id, CheckoutRequest { item_id })
                .await?;
            Outcome::CheckedOut(resp)
        }
        Slash::Context => {
            let view = ctx.client.get_session_context(&ctx.session_id).await?;
            Outcome::Context(Box::new(view))
        }
        Slash::Prune {
            protect_recent_tokens,
        } => {
            let resp = ctx
                .client
                .prune_session(
                    &ctx.session_id,
                    PruneSessionRequest {
                        protect_recent_tokens,
                    },
                )
                .await?;
            Outcome::Pruned(resp)
        }
        Slash::Compact { keep, instructions } => {
            let resp = ctx
                .client
                .compact_session(
                    &ctx.session_id,
                    CompactSessionRequest {
                        summary: None,
                        retained_from_item_id: keep,
                        instructions,
                    },
                )
                .await?;
            Outcome::Compacted(Box::new(resp))
        }
        Slash::Skills => {
            let resources = ctx.client.session_resources(&ctx.session_id).await?;
            Outcome::Skills(resources.skills)
        }
        Slash::Skill { name, arguments } => {
            let expanded = ctx
                .client
                .expand_skill(
                    &ctx.session_id,
                    &name,
                    ExpandSkillRequest {
                        arguments: (!arguments.is_empty()).then_some(arguments),
                    },
                )
                .await?;
            return submit(&ctx, expanded.expanded_text).await;
        }
        Slash::Permissions { action } => match action {
            None => Outcome::PermissionsPanel(Box::new(
                ctx.client.get_session_permissions(&ctx.session_id).await?,
            )),
            Some(PermissionsSubcommand::Mode { mode }) => {
                let updated = ctx
                    .client
                    .update_session_permissions(
                        &ctx.session_id,
                        UpdateSessionPermissionsRequest {
                            mode: Some(PermissionModeDto::from(mode)),
                            ..UpdateSessionPermissionsRequest::default()
                        },
                    )
                    .await?;
                Outcome::PermissionsUpdated(Box::new(updated))
            }
            Some(PermissionsSubcommand::Revoke { grant_id }) => {
                let resp = ctx
                    .client
                    .revoke_session_grant(&ctx.session_id, &grant_id)
                    .await?;
                Outcome::GrantsRevoked {
                    grant_id: Some(grant_id),
                    revoked_count: resp.revoked_count,
                }
            }
            Some(PermissionsSubcommand::Clear) => {
                let resp = ctx.client.clear_session_grants(&ctx.session_id).await?;
                Outcome::GrantsRevoked {
                    grant_id: None,
                    revoked_count: resp.revoked_count,
                }
            }
        },
    })
}

fn active_run(ctx: &CommandContext) -> anyhow::Result<RunId> {
    ctx.active_run_id
        .clone()
        .ok_or_else(|| CliError::invalid_input("no active run").into())
}

async fn submit(ctx: &CommandContext, text: String) -> anyhow::Result<Outcome> {
    let input = ProtocolInput::text(text);
    if let Some(run_id) = &ctx.active_run_id {
        ctx.client
            .enqueue_input(
                &ctx.session_id,
                run_id,
                EnqueueInputRequest {
                    delivery: InputDelivery::Steer,
                    input,
                },
            )
            .await?;
        Ok(Outcome::Steering)
    } else {
        ctx.client
            .start_run(
                &ctx.session_id,
                StartRunRequest {
                    input,
                    max_steps: None,
                    options: None,
                },
                None,
            )
            .await?;
        Ok(Outcome::Started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_text_preserves_quotes_markdown_and_trailing_whitespace() {
        let tail = "  \"code\"\n  $HOME `echo x`  ";
        for line in [
            format!("/follow-up {tail}"),
            format!("/compact {tail}"),
            format!("/compact --keep itm_000012 {tail}"),
            format!("/skill test {tail}"),
        ] {
            let Input(InputKind::Slash(command)) = Input::parse(&line).unwrap() else {
                panic!("expected slash command: {line}");
            };
            let actual = match command {
                Slash::FollowUp { text } => text,
                Slash::Compact { instructions, .. } => instructions.expect("instructions"),
                Slash::Skill { arguments, .. } => arguments,
                _ => panic!("unexpected command for {line}"),
            };
            assert_eq!(actual, tail, "input {line:?}");
        }
    }

    #[test]
    fn compact_context_and_prune_parse_cleanly() {
        let Input(InputKind::Slash(Slash::Compact { keep, instructions })) =
            Input::parse("/compact").unwrap()
        else {
            panic!("expected /compact");
        };
        assert!(keep.is_none());
        assert!(instructions.is_none());

        let Input(InputKind::Slash(Slash::Compact { keep, instructions })) =
            Input::parse("/compact --keep itm_000042").unwrap()
        else {
            panic!("expected /compact --keep");
        };
        assert_eq!(keep, Some("itm_000042".parse().unwrap()));
        assert!(instructions.is_none());

        let Input(InputKind::Slash(Slash::Compact { keep, instructions })) =
            Input::parse("/compact --keep=itm_000042 preserve auth invariants").unwrap()
        else {
            panic!("expected /compact --keep=...");
        };
        assert_eq!(keep, Some("itm_000042".parse().unwrap()));
        assert_eq!(instructions.as_deref(), Some("preserve auth invariants"));

        assert!(matches!(
            Input::parse("/context").unwrap(),
            Input(InputKind::Slash(Slash::Context))
        ));
        assert!(matches!(
            Input::parse("/prune").unwrap(),
            Input(InputKind::Slash(Slash::Prune {
                protect_recent_tokens: None
            }))
        ));
        assert!(matches!(
            Input::parse("/prune 12000").unwrap(),
            Input(InputKind::Slash(Slash::Prune {
                protect_recent_tokens: Some(12_000)
            }))
        ));
    }

    #[test]
    fn commands_validate_arity_and_reject_removed_legacy_commands() {
        for input in [
            "/new extra",
            "/resume",
            "/compact --keep",
            "/compact --keep bad_item_id",
            "/context extra",
            "/prune not_a_number",
            "/prune 100 200",
            "/follow-up   ",
            "/status extra",
            "/model",
            "/models extra",
            "/sessions extra",
            "/approvals",
            "/approve apr_01 allow-once",
            "/branch itm_000001",
            "/templates",
            "/template foo",
            "/unknown",
        ] {
            assert!(Input::parse(input).is_err(), "input {input:?}");
        }
        assert!(Input::parse("/quit").unwrap().exits());
        assert!(Input::parse("/fork").is_ok());
        assert!(Input::parse("/fork itm_000001").is_ok());
        assert!(Input::parse("/model claude-sonnet").is_ok());
        assert!(Input::parse("/models").is_ok());
        assert!(Input::parse("/sessions").is_ok());
        assert!(Input::parse("/sessions -g").is_ok());
        assert!(Input::parse("/sessions --global --all").is_ok());
        assert!(Input::parse("/permissions").is_ok());
        assert!(Input::parse("/permissions mode read-only").is_ok());
        assert!(Input::parse("/permissions revoke grt_1").is_ok());
        assert!(Input::parse("/permissions clear").is_ok());
        assert!(Input::parse("/permissions revoke").is_err());
        assert!(Input::parse("/permissions mode").is_err());
        let help = Schema::command().render_long_help().to_string();
        for command in Schema::command().get_subcommands() {
            assert!(help.contains(command.get_name()));
        }
    }
}
