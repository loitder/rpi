//! Owner-only approval state. Durable facts and runtime waiters are separate.
use super::{
    identity::{fresh_approval_id, now_utc, timestamp_ms},
    owner::Session,
    record::Fact,
};
use crate::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, PermissionEffect, SessionError,
    permissions::{self, Registry, Resource},
};
use rpi_agent::{RegisteredTool, ToolCallDecision};
use rpi_ai::ToolCall;
use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalKind, ApprovalOutcome, ApprovalReply, ApprovalRequest,
    ApprovalScope, ApprovalStatus, ItemId, RunId, Sequence, ServerEventPayload, Timestamp,
    ToolOrigin,
};
use std::collections::BTreeMap;
use tokio::time::Instant;

type CallKey = (RunId, ItemId, String);

pub(super) struct PendingApproval {
    pub entry_id: ItemId,
    pub request: ApprovalRequest,
    registration: RegisteredTool,
    resource: Resource,
    reply: crate::execution::Reply<ToolCallDecision>,
    deadline: Option<Instant>,
}

#[derive(Clone)]
struct Grant {
    registration: RegisteredTool,
    scope: ApprovalScope,
}

struct Permit {
    registration: RegisteredTool,
    call: ToolCall,
    resource: Resource,
    authorization_seq: Sequence,
}

#[derive(Default)]
pub(super) struct Approvals {
    pub options: ApprovalOptions,
    pub registry: Registry,
    pub pending: BTreeMap<ApprovalId, PendingApproval>,
    grants: Vec<Grant>,
    permits: BTreeMap<CallKey, Permit>,
    resolved: BTreeMap<ApprovalId, (ApprovalDecision, ApprovalRequest)>,
}

impl Approvals {
    pub fn new(options: ApprovalOptions, registry: Registry) -> Self {
        Self {
            options,
            registry,
            ..Default::default()
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().filter_map(|p| p.deadline).min()
    }
}

fn blocked(reason: String) -> ToolCallDecision {
    ToolCallDecision::Block {
        reason,
        terminate: false,
    }
}

fn approval_kind(tool_name: &str, origin: &ToolOrigin) -> ApprovalKind {
    match origin {
        ToolOrigin::Builtin => match tool_name {
            "bash" => ApprovalKind::CommandExecution,
            "edit" | "write" => ApprovalKind::FileChange,
            "read" | "grep" | "find" | "ls" => ApprovalKind::FileRead,
            _ => ApprovalKind::ToolExecution,
        },
        ToolOrigin::Mcp { .. } => ApprovalKind::McpTool,
        ToolOrigin::Extension { .. } | ToolOrigin::Dynamic => ApprovalKind::ToolExecution,
        _ => ApprovalKind::ToolExecution,
    }
}

impl Session {
    pub(super) async fn authorize(
        &mut self,
        run_id: RunId,
        call: ToolCall,
        registration: RegisteredTool,
        reply: crate::execution::Reply<ToolCallDecision>,
    ) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.id == run_id && active.cancellation.is_cancelled())
        {
            let _ = reply.send(Ok(blocked("run cancelled before authorization".into())));
            return;
        }
        let result = self
            .prepare_authorization(&run_id, &call, &registration)
            .await;
        match result {
            Ok((entry_id, request, resource, PermissionEffect::Ask)) => {
                let id = request.id.clone();
                let deadline = self
                    .approvals
                    .options
                    .timeout
                    .map(|timeout| Instant::now() + timeout);
                let result = self
                    .commit(Fact::ApprovalRequested {
                        entry_id: entry_id.clone(),
                        request: request.clone(),
                    })
                    .await;
                match result {
                    Ok(_) => {
                        self.approvals.pending.insert(
                            id,
                            PendingApproval {
                                entry_id,
                                request: request.clone(),
                                registration,
                                resource,
                                reply,
                                deadline,
                            },
                        );
                        self.publish();
                        if let Some(run_snap) = self.state.run_snapshot(&run_id, false) {
                            self.emit(ServerEventPayload::RunRequiresAction {
                                run: Box::new(run_snap),
                            });
                        }
                        self.emit(ServerEventPayload::ApprovalRequested {
                            approval: Box::new(request),
                        });
                        self.emit_session_updated();
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Ok((entry_id, request, resource, effect)) => {
                let allowed = effect == PermissionEffect::Allow;
                let result = self
                    .decide(
                        &entry_id,
                        &request,
                        None,
                        if allowed {
                            ApprovalOutcome::Allowed
                        } else {
                            ApprovalOutcome::Denied
                        },
                        request.reason.clone(),
                        None,
                    )
                    .await;
                let decision = result.map(|seq| {
                    if allowed {
                        self.approvals.permits.insert(
                            (run_id, entry_id, call.id.clone()),
                            Permit {
                                registration,
                                call,
                                resource,
                                authorization_seq: seq,
                            },
                        );
                        ToolCallDecision::Allow
                    } else {
                        blocked(request.reason)
                    }
                });
                let _ = reply.send(decision);
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    async fn prepare_authorization(
        &mut self,
        run_id: &RunId,
        call: &ToolCall,
        registration: &RegisteredTool,
    ) -> Result<(ItemId, ApprovalRequest, Resource, PermissionEffect), SessionError> {
        self.check_run(run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::Invalid(
                "run cancelled before authorization".into(),
            ));
        }
        let entry_id = self.state.declared_call(run_id, call)?;
        let item_id = self
            .state
            .tool_item_id(&entry_id, &call.id)
            .unwrap_or_else(|| entry_id.clone());
        let step_index = self.state.current_step_index(run_id).unwrap_or(1);
        if !self.environment.context.tools().iter().any(|tool| {
            tool.same_registration(registration) && tool.declaration().name == call.name
        }) {
            return Err(SessionError::Invalid(
                "tool registration changed before authorization".into(),
            ));
        }
        let origin = self.approvals.registry.origin(registration);
        let resource = Resource::resolve(&self.settings.cwd, call, &origin).await;
        let mut evaluation = permissions::evaluate(
            &self.settings.permissions,
            &call.name,
            &origin,
            &resource,
            &self.settings.cwd,
        )
        .await;
        if evaluation.rule_id.is_none()
            && resource.resolved
            && self.approvals.grants.iter().any(|grant| {
                grant.registration.same_registration(registration) && grant.scope == resource.scope
            })
        {
            evaluation.effect = PermissionEffect::Allow;
            evaluation.reason = "matching live session grant".into();
        }
        if evaluation.effect == PermissionEffect::Allow && !resource.resolved {
            evaluation.effect = PermissionEffect::Ask;
            evaluation.reason =
                "target cannot be resolved reliably; explicit approval required".into();
        }
        if evaluation.effect == PermissionEffect::Ask
            && (self.settings.permissions.mode == ApprovalMode::Never
                || self.approvals.options.channel == ApprovalChannel::Disabled)
        {
            evaluation.effect = PermissionEffect::Deny;
            evaluation.reason =
                "approval required but no approval channel is enabled (or mode is never)".into();
        }
        let session_scope =
            (!evaluation.mandatory && resource.resolved).then(|| resource.scope.clone());
        let mut allowed_decisions = vec![ApprovalDecision::AllowOnce];
        if session_scope.is_some() {
            allowed_decisions.push(ApprovalDecision::AllowSession);
        }
        allowed_decisions.push(ApprovalDecision::Deny);
        allowed_decisions.push(ApprovalDecision::CancelRun);

        let created_at = now_utc();
        let expires_at = self.approvals.options.timeout.map(|timeout| {
            Timestamp::from_unix_millis(timestamp_ms().saturating_add(timeout.as_millis()))
        });
        let kind = approval_kind(&call.name, &origin);
        let request = ApprovalRequest {
            id: fresh_approval_id(),
            session_id: self.state.session_id.clone(),
            run_id: run_id.clone(),
            step_index,
            item_id,
            call_id: call.id.clone(),
            kind,
            tool_name: call.name.clone(),
            origin,
            arguments: call.arguments.clone(),
            cwd: self.settings.cwd.display().to_string(),
            target_path: resource.target.as_ref().map(|p| p.display().to_string()),
            reason: evaluation.reason,
            rule_id: evaluation.rule_id,
            session_scope,
            allowed_decisions,
            status: ApprovalStatus::Pending,
            created_at,
            expires_at,
        };
        Ok((entry_id, request, resource, evaluation.effect))
    }

    async fn decide(
        &mut self,
        entry_id: &ItemId,
        request: &ApprovalRequest,
        approval_id: Option<ApprovalId>,
        outcome: ApprovalOutcome,
        reason: String,
        scope: Option<ApprovalScope>,
    ) -> Result<Sequence, SessionError> {
        let seq = self
            .commit(Fact::PermissionDecided {
                run_id: request.run_id.clone(),
                entry_id: entry_id.clone(),
                item_id: request.item_id.clone(),
                call_id: request.call_id.clone(),
                approval_id: approval_id.clone(),
                outcome,
                reason,
                origin: request.origin.clone(),
                rule_id: request.rule_id.clone(),
                scope,
            })
            .await?;
        if let Some(id) = approval_id {
            let mut resolved = request.clone();
            resolved.status = ApprovalStatus::from(outcome);
            self.emit(ServerEventPayload::ApprovalResolved {
                approval: Box::new(resolved),
            });
            let _ = id;
        }
        Ok(seq)
    }

    pub(super) async fn respond_approval(
        &mut self,
        approval_id: ApprovalId,
        reply: ApprovalReply,
    ) -> Result<ApprovalRequest, SessionError> {
        if let Some((previous_decision, resolved_request)) =
            self.approvals.resolved.get(&approval_id)
        {
            return if *previous_decision == reply.decision {
                Ok(resolved_request.clone())
            } else {
                Err(SessionError::ApprovalConflict(approval_id))
            };
        }
        let pending = self
            .approvals
            .pending
            .get(&approval_id)
            .ok_or_else(|| SessionError::UnknownApproval(approval_id.clone()))?;
        if pending
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.expire_approvals().await;
            return Err(SessionError::UnknownApproval(approval_id));
        }
        self.check_run(&pending.request.run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::UnknownApproval(approval_id));
        }
        if !pending.request.allowed_decisions.contains(&reply.decision) {
            return Err(SessionError::InvalidApprovalDecision(format!(
                "decision `{:?}` is not allowed for approval `{approval_id}`",
                reply.decision
            )));
        }
        let pending = self
            .approvals
            .pending
            .remove(&approval_id)
            .expect("checked pending request");
        let outcome = match reply.decision {
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowSession => {
                ApprovalOutcome::Allowed
            }
            ApprovalDecision::Deny => ApprovalOutcome::Denied,
            ApprovalDecision::CancelRun => ApprovalOutcome::Cancelled,
        };
        if outcome == ApprovalOutcome::Cancelled
            && let Some(active) = &self.active
        {
            active.cancellation.cancel();
        }
        let reason = reply
            .reason
            .clone()
            .unwrap_or_else(|| format!("client decision: {:?}", reply.decision));
        let scope = (reply.decision == ApprovalDecision::AllowSession)
            .then(|| pending.request.session_scope.clone())
            .flatten();
        let committed = self
            .decide(
                &pending.entry_id,
                &pending.request,
                Some(approval_id.clone()),
                outcome,
                reason.clone(),
                scope.clone(),
            )
            .await;
        match committed {
            Ok(seq) => {
                if outcome == ApprovalOutcome::Allowed {
                    if let Some(scope) = scope {
                        self.approvals.grants.push(Grant {
                            registration: pending.registration.clone(),
                            scope,
                        });
                    }
                    let call = ToolCall {
                        id: pending.request.call_id.clone(),
                        name: pending.request.tool_name.clone(),
                        arguments: pending.request.arguments.clone(),
                    };
                    self.approvals.permits.insert(
                        (
                            pending.request.run_id.clone(),
                            pending.entry_id.clone(),
                            pending.request.call_id.clone(),
                        ),
                        Permit {
                            registration: pending.registration,
                            call,
                            resource: pending.resource,
                            authorization_seq: seq,
                        },
                    );
                }
                let mut resolved_request = pending.request;
                resolved_request.status = ApprovalStatus::from(outcome);
                self.approvals
                    .resolved
                    .insert(approval_id, (reply.decision, resolved_request.clone()));
                let _ = pending
                    .reply
                    .send(Ok(if outcome == ApprovalOutcome::Allowed {
                        ToolCallDecision::Allow
                    } else {
                        blocked(reason)
                    }));
                self.publish();
                self.emit_session_updated();
                if outcome == ApprovalOutcome::Cancelled {
                    self.clear_approvals(ApprovalOutcome::Cancelled).await;
                }
                Ok(resolved_request)
            }
            Err(error) => {
                let message = error.to_string();
                let _ = pending.reply.send(Err(error));
                Err(SessionError::Faulted(message))
            }
        }
    }

    pub(super) async fn expire_approvals(&mut self) {
        let expired: Vec<_> = self
            .approvals
            .pending
            .iter()
            .filter(|(_, pending)| {
                pending
                    .deadline
                    .is_some_and(|deadline| deadline <= Instant::now())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.resolve_without_client(&id, ApprovalOutcome::Expired)
                .await;
        }
    }

    async fn resolve_without_client(&mut self, id: &ApprovalId, outcome: ApprovalOutcome) {
        if let Some(pending) = self.approvals.pending.remove(id) {
            let reason = format!("approval {outcome:?}; tool was not executed");
            let result = self
                .decide(
                    &pending.entry_id,
                    &pending.request,
                    Some(id.clone()),
                    outcome,
                    reason.clone(),
                    None,
                )
                .await
                .map(|_| blocked(reason));
            let _ = pending.reply.send(result);
            self.publish();
            self.emit_session_updated();
        }
    }

    pub(super) async fn clear_approvals(&mut self, outcome: ApprovalOutcome) {
        let ids: Vec<_> = self.approvals.pending.keys().cloned().collect();
        for id in ids {
            self.resolve_without_client(&id, outcome).await;
        }
        self.approvals.permits.clear();
    }

    pub(super) async fn start_authorized_tool(
        &mut self,
        run_id: &RunId,
        call: ToolCall,
    ) -> Result<(), SessionError> {
        let entry_id = self.state.declared_call(run_id, &call)?;
        let key = (run_id.clone(), entry_id, call.id.clone());
        let permit =
            self.approvals.permits.remove(&key).ok_or_else(|| {
                SessionError::Invalid("tool start has no execution permit".into())
            })?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
            || permit.call != call
        {
            return Err(SessionError::Invalid(
                "cancelled or changed tool call".into(),
            ));
        }
        if !self
            .environment
            .context
            .tools()
            .iter()
            .any(|tool| tool.same_registration(&permit.registration))
        {
            return Err(SessionError::Invalid(
                "tool registration changed after approval".into(),
            ));
        }
        let resource = Resource::resolve(
            &self.settings.cwd,
            &call,
            &self.approvals.registry.origin(&permit.registration),
        )
        .await;
        if resource != permit.resource {
            return Err(SessionError::Invalid(
                "tool target changed after approval".into(),
            ));
        }
        self.commit(Fact::ToolStarted {
            run_id: run_id.clone(),
            call,
            authorization_seq: permit.authorization_seq,
        })
        .await
        .map(|_| ())
    }
}
