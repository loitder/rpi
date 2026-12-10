use crate::{args::nonblank, error::invalid, sessions::SessionSource};
use clap::{CommandFactory, Parser, Subcommand};
use rpi_harness::{
    ContextProjection, PromptTemplate, Runtime, SessionHandle, SessionTree, SessionView, Skill,
};
use rpi_protocol::{EntryId, PromptInput, RunId, SessionId};

#[derive(Debug, Parser)]
#[command(name = "/", disable_help_flag = true, disable_help_subcommand = true)]
struct Schema {
    #[command(subcommand)]
    command: Slash,
}

#[derive(Debug, Subcommand)]
enum Slash {
    /// Show pending tool approval requests
    Approvals,
    /// Resolve a pending request: once, session, deny or cancel
    Approve {
        id: String,
        decision: ApprovalChoice,
        #[arg(default_value = "", allow_hyphen_values = true)]
        reason: String,
    },
    /// Create and switch to a new session
    New,
    /// Switch to a saved session
    Resume { session: SessionId },
    /// Show committed history and branches
    Tree,
    /// Continue from ENTRY, or root
    Branch { entry: String },
    /// Commit SUMMARY and retain history starting at ENTRY
    Compact {
        entry: EntryId,
        #[arg(value_parser = nonblank, allow_hyphen_values = true)]
        summary: String,
    },
    /// Show the authoritative session snapshot
    Status,
    /// Cancel the active run and wait for cleanup
    Cancel,
    /// Queue text after the active task
    FollowUp {
        #[arg(value_parser = nonblank, allow_hyphen_values = true)]
        text: String,
    },
    /// List available skills
    Skills,
    /// Activate a skill with optional arguments
    Skill {
        name: String,
        #[arg(default_value = "", allow_hyphen_values = true)]
        arguments: String,
    },
    /// List prompt templates
    Templates,
    /// Expand a prompt template
    Template {
        name: String,
        #[arg(default_value = "", allow_hyphen_values = true)]
        arguments: String,
    },
    /// Show commands
    Help,
    /// Cancel and settle every session before exiting
    #[command(alias = "quit")]
    Exit,
}

#[derive(Debug)]
pub(crate) struct Input(InputKind);

#[derive(Debug)]
enum InputKind {
    Prompt(String),
    Slash(Slash),
}

impl Input {
    pub fn parse(line: &str) -> anyhow::Result<Self> {
        let Some(line) = line.strip_prefix('/') else {
            return Ok(Self(InputKind::Prompt(
                nonblank(line).map_err(|e| invalid(&e))?,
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
            "approve" => {
                let (id, rest) = field(rest.trim_start());
                let (decision, reason) = field(rest.trim_start());
                if !id.is_empty() {
                    argv.push(id);
                }
                if !decision.is_empty() {
                    argv.push(decision);
                }
                if !reason.is_empty() {
                    argv.push(reason);
                }
            }
            "compact" | "skill" | "template" => {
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

    pub fn exits(&self) -> bool {
        matches!(self.0, InputKind::Slash(Slash::Exit))
    }

    pub fn cancels(&self) -> bool {
        matches!(self.0, InputKind::Slash(Slash::Cancel))
    }
}

fn field(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace).unwrap_or((text, ""))
}

pub(crate) enum Outcome {
    Approvals(Vec<rpi_protocol::ApprovalRequest>),
    ApprovalResponded(rpi_protocol::ApprovalId),
    Started {
        session_id: SessionId,
        run_id: RunId,
    },
    Steering(RunId),
    Queued(RunId),
    Cancelled(RunId),
    Switched(SessionHandle),
    Snapshot(SessionView),
    Branched(SessionView),
    Tree(SessionTree),
    Compacted {
        entry: EntryId,
        projection: ContextProjection,
        snapshot: SessionView,
    },
    Skills(Vec<Skill>),
    Templates(Vec<PromptTemplate>),
    Help(String),
    ExitRequested,
}

pub(crate) async fn execute(
    runtime: &Runtime,
    source: &SessionSource,
    handle: &SessionHandle,
    input: Input,
) -> anyhow::Result<Outcome> {
    let command = match input.0 {
        InputKind::Prompt(text) => return submit(handle, text).await,
        InputKind::Slash(command) => command,
    };
    Ok(match command {
        Slash::Approvals => Outcome::Approvals(handle.snapshot().pending_approvals),
        Slash::Approve {
            id,
            decision,
            reason,
        } => {
            let request_id = rpi_protocol::ApprovalId(id);
            handle
                .respond_approval(rpi_protocol::ApprovalResponse {
                    request_id: request_id.clone(),
                    decision: decision.into(),
                    reason: (!reason.is_empty()).then_some(reason),
                })
                .await?;
            Outcome::ApprovalResponded(request_id)
        }
        Slash::Exit => Outcome::ExitRequested,
        Slash::Help => Outcome::Help(Schema::command().render_long_help().to_string()),
        Slash::Status => Outcome::Snapshot(handle.snapshot()),
        Slash::Cancel => {
            let run = active(handle)?;
            handle.cancel(run).await?;
            Outcome::Cancelled(run)
        }
        Slash::FollowUp { text } => {
            let run = active(handle)?;
            handle.follow_up(run, PromptInput { text }).await?;
            Outcome::Queued(run)
        }
        Slash::New => Outcome::Switched(source.open(runtime, None).await?),
        Slash::Resume { session } => {
            Outcome::Switched(source.open(runtime, Some(&session.0)).await?)
        }
        Slash::Tree => Outcome::Tree(handle.tree().await?),
        Slash::Branch { entry } => {
            let entry = if entry == "root" {
                None
            } else {
                Some(entry.parse()?)
            };
            handle.navigate(entry).await?;
            Outcome::Branched(handle.snapshot())
        }
        Slash::Compact { entry, summary } => {
            let projection = handle.compact(summary, entry).await?;
            Outcome::Compacted {
                entry,
                projection,
                snapshot: handle.snapshot(),
            }
        }
        Slash::Skills => Outcome::Skills(source.resources.skills.clone()),
        Slash::Templates => Outcome::Templates(source.resources.templates.clone()),
        Slash::Skill { name, arguments } => {
            let skill = source
                .resources
                .skills
                .iter()
                .find(|skill| skill.name == name)
                .ok_or_else(|| invalid("unknown skill; use /skills"))?;
            let text = format!(
                "Use skill {} from {}:\n\n{}\n\n{}",
                skill.name,
                skill.path.display(),
                skill.load().await?,
                arguments
            );
            return submit(handle, text).await;
        }
        Slash::Template { name, arguments } => {
            let template = source
                .resources
                .templates
                .iter()
                .find(|template| template.name == name)
                .ok_or_else(|| invalid("unknown template; use /templates"))?;
            return submit(handle, template.expand(&arguments)).await;
        }
    })
}

fn active(handle: &SessionHandle) -> anyhow::Result<RunId> {
    handle
        .watch()
        .borrow()
        .active_run
        .ok_or_else(|| invalid("no active run").into())
}

async fn submit(handle: &SessionHandle, text: String) -> anyhow::Result<Outcome> {
    let input = PromptInput { text };
    let active = handle.watch().borrow().active_run;
    if let Some(run_id) = active {
        handle.steer(run_id, input).await?;
        Ok(Outcome::Steering(run_id))
    } else {
        let run_id = handle.submit(input).await?;
        Ok(Outcome::Started {
            session_id: handle.session_id().clone(),
            run_id,
        })
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ApprovalChoice {
    Once,
    Session,
    Deny,
    Cancel,
}
impl From<ApprovalChoice> for rpi_protocol::ApprovalDecision {
    fn from(value: ApprovalChoice) -> Self {
        match value {
            ApprovalChoice::Once => Self::Once,
            ApprovalChoice::Session => Self::Session,
            ApprovalChoice::Deny => Self::Deny,
            ApprovalChoice::Cancel => Self::Cancel,
        }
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
            format!("/compact 12 {tail}"),
            format!("/skill test {tail}"),
            format!("/template test {tail}"),
        ] {
            let Input(InputKind::Slash(command)) = Input::parse(&line).unwrap() else {
                panic!("expected slash command: {line}");
            };
            let actual = match command {
                Slash::FollowUp { text } => text,
                Slash::Compact { summary, .. } => summary,
                Slash::Skill { arguments, .. } | Slash::Template { arguments, .. } => arguments,
                _ => panic!("unexpected command for {line}"),
            };
            assert_eq!(actual, tail, "input {line:?}");
        }
    }

    #[test]
    fn commands_validate_arity_and_share_help() {
        for input in [
            "/new extra",
            "/resume",
            "/compact 1",
            "/follow-up   ",
            "/status extra",
            "/unknown",
        ] {
            assert!(Input::parse(input).is_err(), "input {input:?}");
        }
        assert!(Input::parse("/quit").unwrap().exits());
        let help = Schema::command().render_long_help().to_string();
        for command in Schema::command().get_subcommands() {
            assert!(help.contains(command.get_name()));
        }
    }
}
