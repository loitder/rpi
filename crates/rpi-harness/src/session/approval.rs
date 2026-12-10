//! Owner-only approval state. Durable facts and runtime waiters are separate.
use super::{
    identity::{fresh_id, timestamp_ms},
    owner::Session,
    record::Fact,
};
use crate::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, PermissionEffect, RuntimeError, SessionError,
    permissions::{self, Registry, Resource},
};
use rpi_agent::{RegisteredTool, ToolCallDecision};
use rpi_ai::ToolCall;
use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalResponse,
    ApprovalScope, DisplayEvent, EntryId, RunId,
};
use std::collections::BTreeMap;
use tokio::time::Instant;

type CallKey = (RunId, EntryId, String);
pub(super) struct PendingApproval {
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
    authorization_seq: u64,
}
#[derive(Default)]
pub(super) struct Approvals {
    pub options: ApprovalOptions,
    pub registry: Registry,
    pub pending: BTreeMap<ApprovalId, PendingApproval>,
    grants: Vec<Grant>,
    permits: BTreeMap<CallKey, Permit>,
    responses: BTreeMap<ApprovalId, ApprovalResponse>,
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
            .prepare_authorization(run_id, &call, &registration)
            .await;
        match result {
            Ok((request, resource, PermissionEffect::Ask)) => {
                let id = request.request_id.clone();
                let deadline = self
                    .approvals
                    .options
                    .timeout
                    .map(|timeout| Instant::now() + timeout);
                let result = self
                    .commit(Fact::ApprovalRequested {
                        request: request.clone(),
                    })
                    .await;
                match result {
                    Ok(_) => {
                        self.approvals.pending.insert(
                            id,
                            PendingApproval {
                                request: request.clone(),
                                registration,
                                resource,
                                reply,
                                deadline,
                            },
                        );
                        self.emit(DisplayEvent::ApprovalRequested(Box::new(request)));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Ok((request, resource, effect)) => {
                let allowed = effect == PermissionEffect::Allow;
                let result = self
                    .decide(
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
                            (run_id, request.entry_id, call.id.clone()),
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
        run_id: RunId,
        call: &ToolCall,
        registration: &RegisteredTool,
    ) -> Result<(ApprovalRequest, Resource, PermissionEffect), SessionError> {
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
        let request = ApprovalRequest {
            request_id: ApprovalId(fresh_id().0),
            session_id: self.state.session_id.clone(),
            run_id,
            entry_id,
            call_id: call.id.clone(),
            name: call.name.clone(),
            origin,
            arguments: call.arguments.clone(),
            cwd: self.settings.cwd.clone(),
            target: resource.target.clone(),
            reason: evaluation.reason,
            rule_id: evaluation.rule_id,
            session_scope: (!evaluation.mandatory && resource.resolved)
                .then(|| resource.scope.clone()),
            expires_at_ms: self
                .approvals
                .options
                .timeout
                .map(|timeout| timestamp_ms().saturating_add(timeout.as_millis())),
        };
        Ok((request, resource, evaluation.effect))
    }
    async fn decide(
        &mut self,
        request: &ApprovalRequest,
        request_id: Option<ApprovalId>,
        outcome: ApprovalOutcome,
        reason: String,
        scope: Option<ApprovalScope>,
    ) -> Result<u64, SessionError> {
        let seq = self
            .commit(Fact::PermissionDecided {
                run_id: request.run_id,
                entry_id: request.entry_id,
                call_id: request.call_id.clone(),
                request_id: request_id.clone(),
                outcome,
                reason: reason.clone(),
                origin: request.origin.clone(),
                rule_id: request.rule_id.clone(),
                scope,
            })
            .await?;
        self.emit(DisplayEvent::PermissionDecided {
            run_id: request.run_id,
            entry_id: request.entry_id,
            call_id: request.call_id.clone(),
            request_id,
            outcome,
            reason,
        });
        Ok(seq)
    }
    pub(super) async fn respond_approval(
        &mut self,
        response: ApprovalResponse,
    ) -> Result<(), RuntimeError> {
        if let Some(previous) = self.approvals.responses.get(&response.request_id) {
            return if previous == &response {
                Ok(())
            } else {
                Err(RuntimeError::ApprovalConflict(response.request_id))
            };
        }
        let pending = self
            .approvals
            .pending
            .get(&response.request_id)
            .ok_or_else(|| RuntimeError::UnknownApproval(response.request_id.clone()))?;
        if pending
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.expire_approvals().await;
            return Err(RuntimeError::UnknownApproval(response.request_id));
        }
        self.check_run(pending.request.run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(RuntimeError::UnknownApproval(response.request_id));
        }
        if response.decision == ApprovalDecision::Session && pending.request.session_scope.is_none()
        {
            return Err(RuntimeError::InvalidApproval(
                "session approval is not offered for this request".into(),
            ));
        }
        let pending = self
            .approvals
            .pending
            .remove(&response.request_id)
            .expect("checked pending request");
        let outcome = match response.decision {
            ApprovalDecision::Once | ApprovalDecision::Session => ApprovalOutcome::Allowed,
            ApprovalDecision::Deny => ApprovalOutcome::Denied,
            ApprovalDecision::Cancel => ApprovalOutcome::Cancelled,
        };
        if outcome == ApprovalOutcome::Cancelled
            && let Some(active) = &self.active
        {
            active.cancellation.cancel();
        }
        let reason = response
            .reason
            .clone()
            .unwrap_or_else(|| format!("client decision: {:?}", response.decision));
        let scope = (response.decision == ApprovalDecision::Session)
            .then(|| pending.request.session_scope.clone())
            .flatten();
        let committed = self
            .decide(
                &pending.request,
                Some(response.request_id.clone()),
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
                        name: pending.request.name.clone(),
                        arguments: pending.request.arguments.clone(),
                    };
                    self.approvals.permits.insert(
                        (
                            pending.request.run_id,
                            pending.request.entry_id,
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
                self.approvals
                    .responses
                    .insert(response.request_id.clone(), response);
                let _ = pending
                    .reply
                    .send(Ok(if outcome == ApprovalOutcome::Allowed {
                        ToolCallDecision::Allow
                    } else {
                        blocked(reason)
                    }));
                self.publish();
                if outcome == ApprovalOutcome::Cancelled {
                    self.clear_approvals(ApprovalOutcome::Cancelled).await;
                }
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                let _ = pending.reply.send(Err(error));
                Err(RuntimeError::Session(SessionError::Faulted(message)))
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
        run_id: RunId,
        call: ToolCall,
    ) -> Result<(), SessionError> {
        let entry_id = self.state.declared_call(run_id, &call)?;
        let key = (run_id, entry_id, call.id.clone());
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
            run_id,
            call,
            authorization_seq: permit.authorization_seq,
        })
        .await
        .map(|_| ())
    }
}
