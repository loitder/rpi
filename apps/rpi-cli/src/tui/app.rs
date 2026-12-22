//! Pure [`rpi_client::Client`] + [`rpi_protocol::ServerEvent`] driven TUI state machine.

use super::{
    approval_fmt,
    input::{Action, Editor},
    notify,
    permissions::PermissionsPanel,
    sessions::{SessionScope, SessionsPanel},
    skills::Skills,
    terminal::Terminal,
    transcript::Transcript,
    tree::TreePanel,
    trust_prompt::TrustPrompt,
    view::{self, DrawPhase},
};
use crate::{
    command::{self, CommandContext, Input, Outcome},
    connect::ConnectedClient,
    output,
};
use crossterm::event::EventStream;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use rpi_client::{
    Client, ClientEventStream, CloseMode, ListApprovalsQuery, ListItemsQuery, ListSessionsQuery,
};
use rpi_protocol::{
    ApprovalRequest, ApprovalStatusFilter, ArchivedFilter, Item, PermissionModeDto, ResourceEntry,
    RunStatus, ServerEvent, ServerEventPayload, Session, SessionId, SessionPermissionsView,
    SessionStatus, SortOrder, UpdateSessionPermissionsRequest, UpdateSessionRequest,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    process::ExitCode,
    time::Duration,
};
use tokio::time::{self, Instant};

/// All input and event sources share a maximum rate of thirty frames per second.
const FRAME_INTERVAL: Duration = Duration::from_millis(34);
const TOAST_DURATION: Duration = Duration::from_millis(2500);

struct Frames {
    dirty: bool,
    deadline: Instant,
}

impl Frames {
    fn new() -> Self {
        Self {
            dirty: true,
            deadline: Instant::now(),
        }
    }

    fn draw<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut ratatui::Terminal<B>,
        render: impl FnOnce(&mut ratatui::Frame),
    ) -> Result<(), B::Error> {
        terminal.draw(render)?;
        self.dirty = false;
        self.deadline = Instant::now() + FRAME_INTERVAL;
        Ok(())
    }
}

type Operations = FuturesUnordered<BoxFuture<'static, (SessionId, bool, anyhow::Result<Outcome>)>>;
type Subscriptions =
    FuturesUnordered<BoxFuture<'static, (SessionId, anyhow::Result<ClientEventStream>)>>;
type Resyncs = FuturesUnordered<BoxFuture<'static, (SessionId, anyhow::Result<ResyncPayload>)>>;
type PermissionsFetches =
    FuturesUnordered<BoxFuture<'static, (SessionId, anyhow::Result<SessionPermissionsView>)>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResyncKind {
    Initial,
    Full,
    HistoryOnly,
}

struct ResyncPayload {
    session: Option<Session>,
    items: Vec<Item>,
    pending_approvals: Option<Vec<ApprovalRequest>>,
    skills: Option<Vec<ResourceEntry>>,
    permissions: Option<SessionPermissionsView>,
    rebaseline: bool,
}

pub(super) struct UiSession {
    pub session: Session,
    pub items: Vec<Item>,
    pub pending_approvals: Vec<ApprovalRequest>,
    pub approvals: super::approvals::Approvals,
    pub permissions: Option<SessionPermissionsView>,
    pub permissions_panel: PermissionsPanel,
    pub sessions_panel: SessionsPanel,
    pub tree_panel: TreePanel,
    pub trust_prompt: TrustPrompt,
    pub editor: Editor,
    pub transcript: Transcript,
    pub skills: Skills,
    pub last_editor_activity: Option<Instant>,
    pub status_toast: Option<(String, Instant)>,
    pub unread: bool,
}

impl UiSession {
    pub(super) fn new(session: Session) -> Self {
        let mut transcript = Transcript::default();
        transcript.baseline(&session, &[]);
        Self {
            session,
            items: Vec::new(),
            pending_approvals: Vec::new(),
            approvals: super::approvals::Approvals::default(),
            permissions: None,
            permissions_panel: PermissionsPanel::default(),
            sessions_panel: SessionsPanel::default(),
            tree_panel: TreePanel::default(),
            trust_prompt: TrustPrompt::default(),
            editor: Editor::default(),
            transcript,
            skills: Skills::default(),
            last_editor_activity: None,
            status_toast: None,
            unread: false,
        }
    }

    pub(super) fn set_toast(&mut self, message: impl Into<String>) {
        self.status_toast = Some((message.into(), Instant::now() + TOAST_DURATION));
    }

    pub(super) fn active_toast(&self, now: Instant) -> Option<&str> {
        self.status_toast
            .as_ref()
            .filter(|(_, expires)| *expires > now)
            .map(|(text, _)| text.as_str())
    }

    fn upsert_item(&mut self, item: Item) {
        if let Some(existing) = self.items.iter_mut().find(|i| i.id() == item.id()) {
            *existing = item;
        } else {
            self.items.push(item);
        }
        self.transcript.invalidate_history();
    }

    fn input(&mut self, event: crossterm::event::Event) -> Action {
        if self.trust_prompt.is_open() {
            return self
                .trust_prompt
                .event(&event, std::path::Path::new(&self.session.cwd));
        }
        if !self.pending_approvals.is_empty() {
            let transcript_hit = match &event {
                crossterm::event::Event::Mouse(mouse) => {
                    self.transcript.contains(mouse.column, mouse.row)
                }
                _ => false,
            };
            return self.approvals.event(
                &event,
                &self.pending_approvals,
                self.last_editor_activity,
                transcript_hit,
                Instant::now(),
            );
        }
        if self.permissions_panel.is_open() {
            return self
                .permissions_panel
                .event(&event, self.permissions.as_ref());
        }
        if self.sessions_panel.is_open() {
            return self.sessions_panel.event(&event, &self.session.id);
        }
        if self.tree_panel.is_open() {
            return self.tree_panel.event(&event, &self.session.id);
        }
        if self.skills.panel_open() {
            return self
                .skills
                .event(&event, &mut self.editor)
                .unwrap_or(Action::None);
        }
        if let Some(action) = self.transcript.action(&event) {
            return action;
        }
        if let Some(action) = self.skills.event(&event, &mut self.editor) {
            return action;
        }
        let is_typing_event = matches!(
            event,
            crossterm::event::Event::Key(_) | crossterm::event::Event::Paste(_)
        );
        let action = self.editor.event(event);
        if is_typing_event && matches!(action, Action::Changed | Action::Submit(_)) {
            self.last_editor_activity = Some(Instant::now());
        }
        self.skills.sync(&self.editor);
        action
    }
}

pub(crate) struct App {
    client: Client,
    connection_label: String,
    default_cwd: String,
    default_model_id: Option<String>,
    pub(super) current: SessionId,
    pub(super) states: BTreeMap<SessionId, UiSession>,
    operations: Operations,
    subscriptions: Subscriptions,
    resyncs: Resyncs,
    permissions_fetches: PermissionsFetches,
    queue: VecDeque<(SessionId, Input)>,
    busy: BTreeSet<SessionId>,
    events: Option<ClientEventStream>,
    frames: Frames,
    terminal_focused: bool,
    pub(super) exiting: Option<ExitCode>,
}

impl App {
    pub(crate) async fn init(
        client: Client,
        connection_label: String,
        default_cwd: String,
        default_model_id: Option<String>,
        session: Session,
    ) -> anyhow::Result<Self> {
        let session_id = session.id.clone();
        // Subscribe before fetching history so no intermediate event is missed.
        let stream = client.subscribe_session(&session_id, None).await?;
        let initial_items = fetch_all_items(&client, &session_id).await?;
        let initial_skills = client
            .session_resources(&session_id)
            .await
            .map(|r| r.skills)
            .unwrap_or_default();
        let initial_permissions = client.get_session_permissions(&session_id).await.ok();

        let mut ui = UiSession::new(session);
        ui.items = initial_items;
        ui.skills = Skills::new(initial_skills);
        if let Some(ref perms) = initial_permissions {
            ui.trust_prompt.sync(perms);
        }
        ui.permissions = initial_permissions;
        ui.transcript.baseline(&ui.session, &ui.items);

        let mut states = BTreeMap::new();
        states.insert(session_id.clone(), ui);

        Ok(Self {
            client,
            connection_label,
            default_cwd,
            default_model_id,
            current: session_id,
            states,
            operations: Operations::new(),
            subscriptions: Subscriptions::new(),
            resyncs: Resyncs::new(),
            permissions_fetches: PermissionsFetches::new(),
            queue: VecDeque::new(),
            busy: BTreeSet::new(),
            events: Some(stream),
            frames: Frames::new(),
            terminal_focused: true,
            exiting: None,
        })
    }

    fn register_or_update(&mut self, session: Session) {
        let id = session.id.clone();
        if let Some(state) = self.states.get_mut(&id) {
            state.session = session;
        } else {
            self.states.insert(id, UiSession::new(session));
        }
    }

    fn spawn_subscribe(&mut self, session_id: SessionId) {
        let client = self.client.clone();
        self.subscriptions.push(
            async move {
                let res = client
                    .subscribe_session(&session_id, None)
                    .await
                    .map_err(anyhow::Error::from);
                (session_id, res)
            }
            .boxed(),
        );
    }

    fn spawn_resync(&mut self, session_id: SessionId, kind: ResyncKind) {
        let client = self.client.clone();
        self.resyncs.push(
            async move {
                let res = fetch_resync(&client, &session_id, kind).await;
                (session_id, res)
            }
            .boxed(),
        );
    }

    fn spawn_permissions_refresh(&mut self, session_id: SessionId) {
        let client = self.client.clone();
        self.permissions_fetches.push(
            async move {
                let res = client
                    .get_session_permissions(&session_id)
                    .await
                    .map_err(anyhow::Error::from);
                (session_id, res)
            }
            .boxed(),
        );
    }

    fn next_ui_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let state = self.states.get(&self.current)?;
        let toast = state
            .status_toast
            .as_ref()
            .map(|(_, expires)| *expires)
            .filter(|expires| *expires > now);
        let guard = state.approvals.armed_at(now);
        match (toast, guard) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(crate) fn enqueue(&mut self, id: SessionId, input: Input) {
        if input.exits() {
            self.exiting = Some(ExitCode::SUCCESS);
            self.frames.dirty = true;
            return;
        }
        // Cancellation is allowed to bypass a structural operation in progress.
        if input.cancels() || !self.busy.contains(&id) {
            self.start(id, input);
        } else {
            self.queue.push_back((id, input));
        }
    }

    fn start(&mut self, id: SessionId, input: Input) {
        let serial = !input.cancels();
        if serial {
            self.busy.insert(id.clone());
        }
        let (active_run_id, session_cwd) = self
            .states
            .get(&id)
            .map(|s| (s.session.active_run_id.clone(), s.session.cwd.clone()))
            .unwrap_or_else(|| (None, self.default_cwd.clone()));
        let ctx = CommandContext {
            client: self.client.clone(),
            session_id: id.clone(),
            active_run_id,
            default_cwd: session_cwd,
            default_model_id: self.default_model_id.clone(),
        };
        self.operations.push(
            async move {
                let result = command::execute(ctx, input).await;
                (id, serial, result)
            }
            .boxed(),
        );
    }

    fn notice(&mut self, id: &SessionId, text: &str) {
        if let Some(state) = self.states.get_mut(id) {
            state.transcript.notice(text);
            if id != &self.current {
                state.unread = true;
            }
        }
        self.frames.dirty = true;
    }

    fn complete(
        &mut self,
        id: SessionId,
        serial: bool,
        result: anyhow::Result<Outcome>,
    ) -> anyhow::Result<()> {
        if serial {
            self.busy.remove(&id);
        }
        match result {
            Ok(Outcome::Switched(session)) => {
                let target_id = session.id.clone();
                self.register_or_update(*session);
                if id == self.current {
                    self.current = target_id.clone();
                    if let Some(state) = self.states.get_mut(&target_id) {
                        state.unread = false;
                    }
                    self.events = None;
                    self.spawn_subscribe(target_id.clone());
                    self.spawn_resync(target_id, ResyncKind::Initial);
                }
            }
            Ok(Outcome::SessionUpdated(session)) => {
                let sid = session.id.clone();
                let notice =
                    output::format_command_outcome(&Outcome::SessionUpdated(session.clone()))?;
                if let Some(state) = self.states.get_mut(&sid) {
                    state.session = *session;
                    state.transcript.sync(&state.session, &state.items);
                }
                let panel_open = self
                    .states
                    .get(&self.current)
                    .is_some_and(|s| s.sessions_panel.is_open());
                if panel_open {
                    let (scope, include_archived, query) = self
                        .states
                        .get(&self.current)
                        .map(|s| {
                            (
                                s.sessions_panel.scope(),
                                s.sessions_panel.include_archived(),
                                s.sessions_panel.query(),
                            )
                        })
                        .unwrap_or((SessionScope::Project, false, None));
                    self.dispatch_refresh_sessions(scope, include_archived, query);
                } else {
                    for line in notice {
                        self.notice(&sid, &line);
                    }
                }
            }
            Ok(Outcome::SessionsPanel {
                sessions,
                scope,
                include_archived,
                query,
            }) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.transcript.leave_browse();
                    state.skills.close();
                    state.permissions_panel.close();
                    state.tree_panel.close();
                    if state.sessions_panel.is_open()
                        && state.sessions_panel.scope() == scope
                        && state.sessions_panel.include_archived() == include_archived
                        && state.sessions_panel.query() == query
                    {
                        state.sessions_panel.sync(sessions);
                    } else {
                        state
                            .sessions_panel
                            .open(sessions, scope, include_archived, query);
                    }
                    state.unread |= id != self.current;
                }
            }
            Ok(Outcome::Tree(tree)) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.transcript.leave_browse();
                    state.skills.close();
                    state.permissions_panel.close();
                    state.sessions_panel.close();
                    state.tree_panel.open(tree);
                    state.unread |= id != self.current;
                }
            }
            Ok(Outcome::SessionDeleted(deleted_id)) => {
                self.states.remove(&deleted_id);
                if let Some(state) = self.states.get_mut(&self.current) {
                    state.set_toast(format!("Deleted session {deleted_id}"));
                    if state.sessions_panel.is_open() {
                        let scope = state.sessions_panel.scope();
                        let include_archived = state.sessions_panel.include_archived();
                        let query = state.sessions_panel.query();
                        self.dispatch_refresh_sessions(scope, include_archived, query);
                    }
                }
            }
            Ok(Outcome::Skills(skills)) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.transcript.leave_browse();
                    state.sessions_panel.close();
                    state.tree_panel.close();
                    state.skills.open(skills);
                    state.unread |= id != self.current;
                }
            }
            Ok(Outcome::PermissionsPanel(view)) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.transcript.leave_browse();
                    state.skills.close();
                    state.sessions_panel.close();
                    state.tree_panel.close();
                    state.permissions_panel.open(&view);
                    state.permissions = Some(*view);
                    state.unread |= id != self.current;
                }
            }
            Ok(Outcome::PermissionsUpdated(view)) => {
                if let Some(state) = self.states.get_mut(&id) {
                    let toast = permissions_update_toast(state.permissions.as_ref(), &view);
                    state.permissions_panel.sync(&view);
                    state.trust_prompt.sync(&view);
                    state.permissions = Some(*view);
                    state.set_toast(toast);
                }
            }
            Ok(Outcome::GrantsRevoked {
                grant_id,
                revoked_count,
            }) => {
                let msg = if let Some(gid) = grant_id {
                    if revoked_count > 0 {
                        format!("Revoked grant {gid}")
                    } else {
                        format!("No active grant matched {gid}")
                    }
                } else {
                    format!("Cleared {revoked_count} session grant(s)")
                };
                if let Some(state) = self.states.get_mut(&id) {
                    state.set_toast(msg);
                }
                self.spawn_permissions_refresh(id);
            }
            Ok(Outcome::CheckedOut(resp)) => {
                for line in output::format_command_outcome(&Outcome::CheckedOut(resp))? {
                    self.notice(&id, &line);
                }
                self.spawn_resync(id, ResyncKind::HistoryOnly);
            }
            Ok(Outcome::Pruned(resp)) => {
                let pruned_any = resp.pruned_count > 0;
                for line in output::format_command_outcome(&Outcome::Pruned(resp))? {
                    if let Some(state) = self.states.get_mut(&id) {
                        state.set_toast(line.clone());
                    }
                    self.notice(&id, &line);
                }
                if pruned_any {
                    self.spawn_resync(id, ResyncKind::HistoryOnly);
                }
            }
            Ok(Outcome::Compacted(resp)) => {
                for line in output::format_command_outcome(&Outcome::Compacted(resp))? {
                    self.notice(&id, &line);
                }
                self.spawn_resync(id, ResyncKind::HistoryOnly);
            }
            Ok(outcome) => {
                for line in output::format_command_outcome(&outcome)? {
                    self.notice(&id, &line);
                }
            }
            Err(error) => {
                if !serial && let Some(state) = self.states.get_mut(&id) {
                    state.approvals.failed(format!("{error:#}"));
                    if state.sessions_panel.is_open() {
                        state.sessions_panel.set_notice(format!("{error:#}"));
                    }
                }
                self.notice(&id, &format!("{error:#}"));
            }
        }
        self.frames.dirty = true;
        Ok(())
    }

    fn apply_subscription(
        &mut self,
        session_id: SessionId,
        result: anyhow::Result<ClientEventStream>,
    ) {
        if session_id != self.current {
            return;
        }
        match result {
            Ok(stream) => {
                self.events = Some(stream);
            }
            Err(err) => {
                self.notice(&session_id, &format!("Event stream failed: {err:#}"));
            }
        }
        self.frames.dirty = true;
    }

    fn apply_resync(&mut self, session_id: SessionId, result: anyhow::Result<ResyncPayload>) {
        match result {
            Ok(payload) => {
                if let Some(state) = self.states.get_mut(&session_id) {
                    if let Some(session) = payload.session {
                        state.session = session;
                    }
                    state.items = payload.items;
                    if let Some(approvals) = payload.pending_approvals {
                        state.pending_approvals = approvals;
                    }
                    if let Some(skills) = payload.skills
                        && !state.skills.panel_open()
                    {
                        state.skills = Skills::new(skills);
                    }
                    if let Some(permissions) = payload.permissions {
                        state.permissions_panel.sync(&permissions);
                        state.trust_prompt.sync(&permissions);
                        state.permissions = Some(permissions);
                    }
                    if payload.rebaseline {
                        state.transcript.baseline(&state.session, &state.items);
                    } else {
                        state.transcript.invalidate_history();
                        state.transcript.sync(&state.session, &state.items);
                    }
                }
            }
            Err(err) => {
                self.notice(&session_id, &format!("Resync failed: {err:#}"));
            }
        }
        self.frames.dirty = true;
    }

    fn apply_permissions(
        &mut self,
        session_id: SessionId,
        result: anyhow::Result<SessionPermissionsView>,
    ) {
        if let Ok(view) = result
            && let Some(state) = self.states.get_mut(&session_id)
        {
            state.permissions_panel.sync(&view);
            state.trust_prompt.sync(&view);
            state.permissions = Some(view);
            self.frames.dirty = true;
        }
    }

    pub(crate) fn apply_event(&mut self, event: ServerEvent) {
        let sid = event.session_id.clone();
        let Some(state) = self.states.get_mut(&sid) else {
            return;
        };

        let mut resync_kind: Option<ResyncKind> = None;
        let mut refresh_permissions = false;
        let mut notify_title: Option<String> = None;
        let mut notices: Vec<String> = Vec::new();

        match &event.payload {
            ServerEventPayload::StreamConnected {
                session,
                pending_approvals,
            } => {
                let record_changed = state.session.record_seq != session.record_seq;
                state.session = (**session).clone();
                state.pending_approvals = pending_approvals.clone();
                state.transcript.baseline(&state.session, &state.items);
                if record_changed
                    || (state.items.is_empty() && state.session.record_seq.value() > 0)
                {
                    resync_kind = Some(ResyncKind::Initial);
                }
            }
            ServerEventPayload::StreamResyncRequired { .. } => {
                state.transcript.lagged(&state.session, &state.items);
                resync_kind = Some(ResyncKind::Full);
            }
            ServerEventPayload::SessionUpdated { session } => {
                let prev_record = state.session.record_seq;
                state.session = (**session).clone();
                state.transcript.sync(&state.session, &state.items);
                if state.session.record_seq > prev_record && state.session.active_run_id.is_none() {
                    resync_kind = Some(ResyncKind::HistoryOnly);
                }
            }
            ServerEventPayload::SessionClosed { reason } => {
                state.session.status = SessionStatus::Closed;
                state.session.active_run_id = None;
                state.pending_approvals.clear();
                notices.push(format!("Session closed ({reason:?})."));
            }
            ServerEventPayload::RunCreated { run }
            | ServerEventPayload::RunStarted { run }
            | ServerEventPayload::RunRequiresAction { run } => {
                state.session.active_run_id = Some(run.id.clone());
                state.session.status = match run.status {
                    RunStatus::RequiresAction => SessionStatus::RequiresAction,
                    RunStatus::Cancelling => SessionStatus::Cancelling,
                    _ => SessionStatus::Busy,
                };
                state.session.record_seq = state.session.record_seq.max(event.record_seq);
                state.transcript.sync(&state.session, &state.items);
            }
            ServerEventPayload::RunCompleted { run } => {
                state.session.active_run_id = None;
                state.session.status = SessionStatus::Idle;
                state.session.record_seq = state.session.record_seq.max(event.record_seq);
                state.transcript.settled(&run.id);
                if run.status != RunStatus::Completed {
                    notices.push(format!("Run {} {:?}", run.id, run.status));
                }
                if let Some(details) = &run.incomplete_details {
                    notices.push(format!("Run incomplete ({:?})", details.reason));
                }
                if let Some(error) = &run.error {
                    notices.push(error.message.clone());
                }
            }
            ServerEventPayload::ItemStarted { item, .. }
            | ServerEventPayload::ItemCompleted { item, .. } => {
                state.upsert_item((**item).clone());
                state.session.record_seq = state.session.record_seq.max(event.record_seq);
                state.transcript.event(&event, &state.session, &state.items);
            }
            ServerEventPayload::ItemDelta { .. } | ServerEventPayload::StepRetrying { .. } => {
                state.transcript.event(&event, &state.session, &state.items);
            }
            ServerEventPayload::ContextPruned {
                trigger,
                pruned_count,
                saved_tokens,
                ..
            } => {
                state.session.record_seq = state.session.record_seq.max(event.record_seq);
                if *pruned_count > 0 {
                    if *trigger == rpi_protocol::ContextTrigger::Auto {
                        state.set_toast(format!(
                            "Auto-pruned {pruned_count} tool output(s) (-{saved_tokens} tok)"
                        ));
                    }
                    if state.session.active_run_id.is_none() {
                        resync_kind = Some(ResyncKind::HistoryOnly);
                    }
                }
            }
            ServerEventPayload::ApprovalRequested { approval } => {
                state.session.status = SessionStatus::RequiresAction;
                if let Some(existing) = state
                    .pending_approvals
                    .iter_mut()
                    .find(|req| req.id == approval.id)
                {
                    *existing = (**approval).clone();
                } else {
                    notify_title = Some(approval_fmt::action_title(approval));
                    state.pending_approvals.push((**approval).clone());
                }
            }
            ServerEventPayload::ApprovalResolved { approval } => {
                state.pending_approvals.retain(|req| req.id != approval.id);
                if state.pending_approvals.is_empty()
                    && state.session.status == SessionStatus::RequiresAction
                {
                    state.session.status = SessionStatus::Busy;
                }
                refresh_permissions = true;
            }
            _ => {}
        }

        if sid != self.current {
            state.unread = true;
        }
        for line in notices {
            self.notice(&sid, &line);
        }
        if let Some(kind) = resync_kind {
            self.spawn_resync(sid.clone(), kind);
        }
        if refresh_permissions {
            self.spawn_permissions_refresh(sid);
        }
        if !self.terminal_focused
            && let Some(title) = notify_title
        {
            notify::approval_requested(&title);
        }
        self.frames.dirty = true;
    }

    fn dispatch_action(&mut self, action: Action) -> anyhow::Result<()> {
        let changed = action != Action::None;
        match action {
            Action::Approve(approval_id, reply) => {
                let client = self.client.clone();
                let id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .reply_approval(&approval_id, reply)
                            .await
                            .map(|_| Outcome::ApprovalResponded)
                            .map_err(Into::into);
                        (id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::CyclePermissionMode => {
                let state = &self.states[&self.current];
                let current_mode = state
                    .permissions
                    .as_ref()
                    .map(|p| p.mode)
                    .unwrap_or(PermissionModeDto::Auto);
                let next = next_cycle_permission_mode(current_mode);
                self.dispatch_set_permission_mode(next);
            }
            Action::SetPermissionMode(mode) => {
                self.dispatch_set_permission_mode(mode);
            }
            Action::SetWorkspaceTrust(action) => {
                self.dispatch_update_permissions(UpdateSessionPermissionsRequest {
                    workspace_trust: Some(action),
                    ..UpdateSessionPermissionsRequest::default()
                });
            }
            Action::RevokeGrant(grant_id) => {
                let client = self.client.clone();
                let id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .revoke_session_grant(&id, &grant_id)
                            .await
                            .map(|resp| Outcome::GrantsRevoked {
                                grant_id: Some(grant_id),
                                revoked_count: resp.revoked_count,
                            })
                            .map_err(Into::into);
                        (id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::ClearGrants => {
                let client = self.client.clone();
                let id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .clear_session_grants(&id)
                            .await
                            .map(|resp| Outcome::GrantsRevoked {
                                grant_id: None,
                                revoked_count: resp.revoked_count,
                            })
                            .map_err(Into::into);
                        (id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::RefreshPermissions => {
                self.spawn_permissions_refresh(self.current.clone());
            }
            Action::Cancel => self.cancel()?,
            Action::Exit => self.exiting = Some(ExitCode::SUCCESS),
            Action::Submit(line) => match Input::parse(&line) {
                Ok(input) => self.enqueue(self.current.clone(), input),
                Err(error) => self.notice(&self.current.clone(), &format!("{error:#}")),
            },
            Action::NewSession => self.enqueue(self.current.clone(), Input::parse("/new")?),
            Action::ResumeSession(target_id) => {
                if target_id != self.current {
                    let input = Input::parse(&format!("/resume {target_id}"))?;
                    self.enqueue(self.current.clone(), input);
                }
            }
            Action::RefreshSessions {
                scope,
                include_archived,
                query,
            } => {
                self.dispatch_refresh_sessions(scope, include_archived, query);
            }
            Action::ForkSession {
                session_id,
                from_item_id,
            } => {
                let client = self.client.clone();
                let current_id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = async {
                            let forked = client
                                .fork_session(
                                    &session_id,
                                    rpi_protocol::ForkSessionRequest {
                                        from_item_id,
                                        title: None,
                                        metadata: None,
                                    },
                                )
                                .await?;
                            let opened = client
                                .open_session(
                                    &forked.id,
                                    rpi_protocol::OpenSessionRequest::default(),
                                )
                                .await?;
                            Ok::<Outcome, anyhow::Error>(Outcome::Switched(Box::new(
                                opened.session,
                            )))
                        }
                        .await;
                        (current_id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::CheckoutNode(item_id) => {
                let target = item_id
                    .as_ref()
                    .map_or_else(|| "root".to_owned(), ToString::to_string);
                let input = Input::parse(&format!("/checkout {target}"))?;
                self.enqueue(self.current.clone(), input);
            }
            Action::RenameSession { session_id, title } => {
                let client = self.client.clone();
                let current_id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .update_session(
                                &session_id,
                                UpdateSessionRequest {
                                    title: Some(title),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map(|updated| Outcome::SessionUpdated(Box::new(updated)))
                            .map_err(Into::into);
                        (current_id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::ArchiveSession {
                session_id,
                archived,
            } => {
                let client = self.client.clone();
                let current_id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .update_session(
                                &session_id,
                                UpdateSessionRequest {
                                    archived: Some(archived),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map(|updated| Outcome::SessionUpdated(Box::new(updated)))
                            .map_err(Into::into);
                        (current_id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::DeleteSession(session_id) => {
                let client = self.client.clone();
                let current_id = self.current.clone();
                self.operations.push(
                    async move {
                        let result = client
                            .delete_session(&session_id, CloseMode::Graceful)
                            .await
                            .map(|resp| Outcome::SessionDeleted(resp.id))
                            .map_err(Into::into);
                        (current_id, false, result)
                    }
                    .boxed(),
                );
            }
            Action::NextSession => {
                let ids: Vec<_> = self.states.keys().cloned().collect();
                if ids.len() > 1 {
                    let index = ids.iter().position(|id| *id == self.current).unwrap_or(0);
                    let next = &ids[(index + 1) % ids.len()];
                    let input = Input::parse(&format!("/resume {next}"))?;
                    self.enqueue(self.current.clone(), input);
                }
            }
            Action::ScrollUp | Action::ScrollDown => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .scroll(action == Action::ScrollUp),
            Action::ScrollLines(rows) => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .scroll_lines(rows),
            Action::ToggleBrowse => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .toggle_browse(),
            Action::LeaveBrowse => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .leave_browse(),
            Action::SelectTool(direction) => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .select_tool(direction),
            Action::ToggleTool => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .toggle_selected(),
            Action::ToggleDetails => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .toggle_details(),
            Action::Click(column, row) => self
                .states
                .get_mut(&self.current)
                .expect("current session registered")
                .transcript
                .click(column, row),
            Action::Changed | Action::None => {}
        }
        if changed {
            self.frames.dirty = true;
        }
        Ok(())
    }

    fn dispatch_refresh_sessions(
        &mut self,
        scope: SessionScope,
        include_archived: bool,
        text_query: Option<String>,
    ) {
        let client = self.client.clone();
        let id = self.current.clone();
        let cwd = self
            .states
            .get(&id)
            .map(|s| s.session.cwd.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        self.operations.push(
            async move {
                let archived = if include_archived {
                    ArchivedFilter::All
                } else {
                    ArchivedFilter::False
                };
                let mut query = ListSessionsQuery::new().with_archived(archived);
                match scope {
                    SessionScope::Project => {
                        query = query.with_project_cwd(cwd);
                    }
                    SessionScope::ExactCwd => {
                        query = query.with_cwd(cwd);
                    }
                    SessionScope::Global => {}
                }
                if let Some(ref q) = text_query {
                    query = query.with_query(q.clone());
                }
                let result = client
                    .list_sessions(query)
                    .await
                    .map(|page| Outcome::SessionsPanel {
                        sessions: page.data,
                        scope,
                        include_archived,
                        query: text_query,
                    })
                    .map_err(Into::into);
                (id, false, result)
            }
            .boxed(),
        );
    }

    fn dispatch_set_permission_mode(&mut self, mode: PermissionModeDto) {
        self.dispatch_update_permissions(UpdateSessionPermissionsRequest {
            mode: Some(mode),
            ..UpdateSessionPermissionsRequest::default()
        });
    }

    fn dispatch_update_permissions(&mut self, req: UpdateSessionPermissionsRequest) {
        let client = self.client.clone();
        let id = self.current.clone();
        self.operations.push(
            async move {
                let result = client
                    .update_session_permissions(&id, req)
                    .await
                    .map(|updated| Outcome::PermissionsUpdated(Box::new(updated)))
                    .map_err(Into::into);
                (id, false, result)
            }
            .boxed(),
        );
    }

    fn cancel(&mut self) -> anyhow::Result<()> {
        let state = self
            .states
            .get_mut(&self.current)
            .expect("current session registered");
        if state.pending_approvals.is_empty()
            && (state.permissions_panel.close()
                || state.sessions_panel.close()
                || state.tree_panel.close()
                || state.skills.close())
        {
            self.frames.dirty = true;
            return Ok(());
        }
        if state.session.active_run_id.is_some() {
            let current = self.current.clone();
            self.enqueue(current.clone(), Input::parse("/cancel")?);
            self.notice(&current, "Cancelling; waiting for tools to settle...");
        } else {
            self.exiting = Some(ExitCode::from(130));
        }
        Ok(())
    }

    fn drain_queue(&mut self) {
        while let Some(index) = self
            .queue
            .iter()
            .position(|(id, _)| !self.busy.contains(id))
        {
            let (id, input) = self.queue.remove(index).expect("queued command exists");
            self.start(id, input);
        }
    }

    /// Drives one async step of the state machine (used by headless tests and the terminal loop).
    #[cfg(test)]
    pub(crate) async fn step_once(&mut self) -> anyhow::Result<()> {
        self.drain_queue();
        tokio::select! {
            Some((id, serial, result)) = self.operations.next() => {
                self.complete(id, serial, result)?;
            }
            Some((id, result)) = self.subscriptions.next() => {
                self.apply_subscription(id, result);
            }
            Some((id, result)) = self.resyncs.next() => {
                self.apply_resync(id, result);
            }
            Some((id, result)) = self.permissions_fetches.next() => {
                self.apply_permissions(id, result);
            }
            frame = next_event(&mut self.events), if self.events.is_some() => {
                match frame {
                    Some(Ok(event)) => self.apply_event(event),
                    Some(Err(err)) => {
                        let current = self.current.clone();
                        self.notice(&current, &format!("Event stream error: {err}"));
                        self.events = None;
                    }
                    None => {
                        self.events = None;
                    }
                }
            }
        }
        Ok(())
    }
}

fn permissions_update_toast(
    previous: Option<&SessionPermissionsView>,
    updated: &SessionPermissionsView,
) -> String {
    if let Some(prev) = previous
        && (prev.workspace_trust != updated.workspace_trust
            || (!prev.workspace_trust_known && updated.workspace_trust_known))
    {
        return if updated.workspace_trust == "trusted" {
            "Workspace trusted".into()
        } else {
            "Continuing without repository allow rules".into()
        };
    }
    let mode_label = view::permission_mode_label(updated.mode, false).0;
    format!("Mode switched to {mode_label} ({})", updated.sandbox_mode)
}

pub(super) fn next_cycle_permission_mode(current: PermissionModeDto) -> PermissionModeDto {
    match current {
        PermissionModeDto::Auto => PermissionModeDto::ReadOnly,
        PermissionModeDto::ReadOnly | PermissionModeDto::FullAccess => PermissionModeDto::Auto,
    }
}

async fn next_event(
    stream: &mut Option<ClientEventStream>,
) -> Option<Result<ServerEvent, rpi_client::ClientError>> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn fetch_all_items(client: &Client, session_id: &SessionId) -> anyhow::Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut query = ListItemsQuery::new()
            .with_order(SortOrder::Asc)
            .with_limit(200);
        if let Some(c) = cursor {
            query = query.with_cursor(c);
        }
        let page = client.list_items(session_id, query).await?;
        items.extend(page.data);
        if page.has_more {
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        } else {
            break;
        }
    }
    Ok(items)
}

async fn fetch_resync(
    client: &Client,
    session_id: &SessionId,
    kind: ResyncKind,
) -> anyhow::Result<ResyncPayload> {
    match kind {
        ResyncKind::Initial => {
            let items = fetch_all_items(client, session_id).await?;
            let skills = client
                .session_resources(session_id)
                .await
                .map(|r| r.skills)
                .ok();
            let permissions = client.get_session_permissions(session_id).await.ok();
            Ok(ResyncPayload {
                session: None,
                items,
                pending_approvals: None,
                skills,
                permissions,
                rebaseline: true,
            })
        }
        ResyncKind::HistoryOnly => {
            let items = fetch_all_items(client, session_id).await?;
            Ok(ResyncPayload {
                session: None,
                items,
                pending_approvals: None,
                skills: None,
                permissions: None,
                rebaseline: false,
            })
        }
        ResyncKind::Full => {
            let session = client.get_session(session_id).await?;
            let items = fetch_all_items(client, session_id).await?;
            let approvals = client
                .list_approvals(
                    ListApprovalsQuery::new()
                        .with_session_id(session_id.clone())
                        .with_status(ApprovalStatusFilter::Pending),
                )
                .await?
                .data;
            let skills = client
                .session_resources(session_id)
                .await
                .map(|r| r.skills)
                .ok();
            let permissions = client.get_session_permissions(session_id).await.ok();
            Ok(ResyncPayload {
                session: Some(session),
                items,
                pending_approvals: Some(approvals),
                skills,
                permissions,
                rebaseline: true,
            })
        }
    }
}

pub(crate) async fn run(
    conn: ConnectedClient,
    session: Session,
    default_model_id: Option<String>,
) -> anyhow::Result<ExitCode> {
    let mut terminal = Terminal::enter()?;
    let mut app = App::init(
        conn.client.clone(),
        conn.label.clone(),
        conn.cwd.to_string_lossy().into_owned(),
        default_model_id,
        session,
    )
    .await?;

    let result = drive(&mut terminal, &mut app).await;
    let mut failure = None;
    let mut drawing = result.is_ok();
    if !drawing {
        terminal.restore();
    }
    app.frames.dirty = true;

    // Wait for accepted operations to complete before tearing down.
    while !app.operations.is_empty() {
        tokio::select! {
            Some((id, serial, res)) = app.operations.next() => {
                if let Err(err) = app.complete(id, serial, res) {
                    failure.get_or_insert(err);
                }
            }
            _ = time::sleep_until(app.frames.deadline), if drawing && app.frames.dirty => {
                closing_frame(&mut terminal, &mut app, &mut drawing, &mut failure);
            }
        }
    }
    if drawing && app.frames.dirty {
        time::sleep_until(app.frames.deadline).await;
        closing_frame(&mut terminal, &mut app, &mut drawing, &mut failure);
    }

    // Release event stream before shutting down.
    app.events = None;

    // Embedded mode shuts down ServerHost (settling local sessions & MCP).
    // Remote / Attach mode drops the client without cancelling server-side runs.
    let shutdown = if conn.is_embedded() {
        conn.shutdown().await
    } else {
        Ok(())
    };

    let code = result?;
    shutdown?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(code)
}

fn closing_frame(
    terminal: &mut Terminal,
    app: &mut App,
    drawing: &mut bool,
    failure: &mut Option<anyhow::Error>,
) {
    if let Err(error) = app.frames.draw(&mut terminal.inner, |frame| {
        view::draw(
            frame,
            &app.current,
            &mut app.states,
            &app.connection_label,
            DrawPhase::Closing,
        )
    }) {
        terminal.restore();
        *drawing = false;
        failure.get_or_insert(error.into());
    }
    app.frames.dirty = false;
}

async fn drive(terminal: &mut Terminal, app: &mut App) -> anyhow::Result<ExitCode> {
    let mut input = EventStream::new();
    app.frames.draw(&mut terminal.inner, |frame| {
        view::draw(
            frame,
            &app.current,
            &mut app.states,
            &app.connection_label,
            DrawPhase::Active,
        )
    })?;
    loop {
        if let Some(code) = app.exiting {
            return Ok(code);
        }
        app.drain_queue();
        let ui_deadline = app.next_ui_deadline();
        tokio::select! {
            Some((id, serial, result)) = app.operations.next() => {
                app.complete(id, serial, result)?;
            }
            Some((id, result)) = app.subscriptions.next() => {
                app.apply_subscription(id, result);
            }
            Some((id, result)) = app.resyncs.next() => {
                app.apply_resync(id, result);
            }
            Some((id, result)) = app.permissions_fetches.next() => {
                app.apply_permissions(id, result);
            }
            _ = async {
                if let Some(deadline) = ui_deadline {
                    time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                app.frames.dirty = true;
            }
            received = tokio::signal::ctrl_c() => {
                received?;
                app.cancel()?;
            }
            event = input.next() => {
                let action = match event {
                    Some(Ok(crossterm::event::Event::FocusLost)) => {
                        app.terminal_focused = false;
                        Action::None
                    }
                    Some(Ok(crossterm::event::Event::FocusGained)) => {
                        app.terminal_focused = true;
                        Action::None
                    }
                    Some(Ok(event)) => app
                        .states
                        .get_mut(&app.current)
                        .expect("current session registered")
                        .input(event),
                    Some(Err(error)) => return Err(error.into()),
                    None => Action::Exit,
                };
                app.dispatch_action(action)?;
            }
            frame = next_event(&mut app.events), if app.events.is_some() => {
                match frame {
                    Some(Ok(event)) => app.apply_event(event),
                    Some(Err(err)) => {
                        let current = app.current.clone();
                        app.notice(&current, &format!("Event stream error: {err}"));
                        app.events = None;
                    }
                    None => {
                        app.events = None;
                    }
                }
            }
            _ = time::sleep_until(app.frames.deadline), if app.frames.dirty => {
                app.frames.draw(&mut terminal.inner, |frame| {
                    view::draw(
                        frame,
                        &app.current,
                        &mut app.states,
                        &app.connection_label,
                        DrawPhase::Active,
                    )
                })?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::transcript::fixture_session;
    use rpi_protocol::{ApprovalDecision, ApprovalReply, ResyncReason, Sequence, Timestamp};
    use rpi_server::{BootstrapOverrides, HttpServer, ServerHost};
    use serde_json::{Value, json};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Arc,
        thread,
    };

    fn spawn_mock_llm(responses: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut bytes = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let n = socket.read(&mut chunk).unwrap();
                    assert_ne!(n, 0, "client closed before sending request");
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                        let size: usize = headers
                            .lines()
                            .find_map(|s| s.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap();
                        if bytes.len() >= end + 4 + size {
                            requests.push(
                                serde_json::from_slice(&bytes[end + 4..end + 4 + size]).unwrap(),
                            );
                            break;
                        }
                    }
                }
                let body = format!("data: {response}\n\ndata: [DONE]\n\n");
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            requests
        });
        (base_url, handle)
    }

    fn write_test_config(root: &std::path::Path, base_url: &str) -> std::path::PathBuf {
        let cfg = root.join("config.toml");
        std::fs::write(
            &cfg,
            format!(
                r#"
model = "local/fixture-1"

[providers.local]
api = "openai-chat"
base_url = "{base_url}"
models = ["fixture-1", "fixture-2"]
max_tokens = 128

[permissions]
mode = "auto"

[[permissions.rules]]
id = "ask-write"
effect = "ask"
tool = "write"
"#
            ),
        )
        .unwrap();
        cfg
    }

    #[test]
    fn browsing_tools_preserves_the_editor_draft_and_keeps_global_shortcuts() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut state = UiSession::new(fixture_session());
        state.input(Event::Paste("draft\nsecond line".into()));
        let cursor = state.editor.area.cursor();
        state.transcript.toggle_browse();
        for (code, modifiers, expected) in [
            (KeyCode::Enter, KeyModifiers::NONE, Action::ToggleTool),
            (KeyCode::Up, KeyModifiers::NONE, Action::SelectTool(-1)),
            (KeyCode::Down, KeyModifiers::NONE, Action::SelectTool(1)),
            (KeyCode::Char('x'), KeyModifiers::NONE, Action::None),
            (KeyCode::Char('u'), KeyModifiers::CONTROL, Action::None),
            (KeyCode::Enter, KeyModifiers::ALT, Action::ToggleTool),
            (KeyCode::Char('c'), KeyModifiers::CONTROL, Action::Cancel),
            (
                KeyCode::Char('o'),
                KeyModifiers::CONTROL,
                Action::ToggleDetails,
            ),
            (KeyCode::Tab, KeyModifiers::NONE, Action::NextSession),
            (KeyCode::F(6), KeyModifiers::NONE, Action::ToggleBrowse),
            (KeyCode::Esc, KeyModifiers::NONE, Action::LeaveBrowse),
        ] {
            assert_eq!(
                state.input(Event::Key(KeyEvent::new(code, modifiers))),
                expected
            );
            assert_eq!(state.editor.area.lines(), ["draft", "second line"]);
            assert_eq!(state.editor.area.cursor(), cursor);
        }
        assert_eq!(
            state.input(Event::Paste("accidental paste".into())),
            Action::None
        );
        state.transcript.leave_browse();
        assert_eq!(
            state.input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))),
            Action::Submit("draft\nsecond line".into())
        );
    }

    #[test]
    fn shift_tab_cycles_safe_modes_and_never_enters_full_access() {
        assert_eq!(
            next_cycle_permission_mode(PermissionModeDto::Auto),
            PermissionModeDto::ReadOnly
        );
        assert_eq!(
            next_cycle_permission_mode(PermissionModeDto::ReadOnly),
            PermissionModeDto::Auto
        );
        // FullAccess returns safely to Auto and never cycles back into FullAccess.
        assert_eq!(
            next_cycle_permission_mode(PermissionModeDto::FullAccess),
            PermissionModeDto::Auto
        );
    }

    #[tokio::test(start_paused = true)]
    async fn burst_updates_merge_frames_and_idle_does_not_draw() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut frames = Frames::new();
        let mut draws = 0;
        frames.draw(&mut terminal, |_| draws += 1).unwrap();
        let start = Instant::now();
        let mut events = futures::stream::iter(0..1_000);
        let mut remaining = 1_000;
        while remaining > 0 || frames.dirty {
            tokio::select! {
                Some(_) = events.next() => { frames.dirty = true; remaining -= 1; }
                _ = time::sleep_until(frames.deadline), if frames.dirty => {
                    frames.draw(&mut terminal, |_| draws += 1).unwrap();
                }
            }
        }
        assert_eq!(
            draws, 2,
            "a burst shares one frame after the initial render"
        );
        assert_eq!(Instant::now() - start, FRAME_INTERVAL);
        let idle = time::sleep(Duration::from_millis(300));
        tokio::pin!(idle);
        tokio::select! {
            _ = &mut idle => {}
            _ = time::sleep_until(frames.deadline), if frames.dirty => {
                panic!("idle scheduler requested a draw");
            }
        }
        assert_eq!(draws, 2);
    }

    #[tokio::test]
    async fn headless_state_machine_drives_stream_model_switch_skill_fork_approval_and_resync() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = root.path().join(".agents/skills/review");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: Review code\n---\nEXPANDED_SKILL_BODY",
        )
        .unwrap();

        let (base_url, mock_handle) = spawn_mock_llm(vec![
            // 1. /skill review args -> triggers write tool requiring approval
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"write","arguments":"{\"path\":\"out.txt\",\"content\":\"approved\"}"}}]},"finish_reason":"tool_calls"}]}),
            // 2. Final answer after approval granted
            json!({"choices":[{"index":0,"delta":{"content":"All done."},"finish_reason":"stop"}]}),
        ]);
        let cfg = write_test_config(root.path(), &base_url);
        let host_cfg = rpi_config::HostConfig::load(None, Some(&cfg)).unwrap();
        let host = ServerHost::from_host_config(
            host_cfg,
            BootstrapOverrides {
                cwd: Some(root.path().to_path_buf()),
                session_dir: Some(root.path().join("sessions")),
                ..BootstrapOverrides::default()
            },
        )
        .await
        .unwrap();
        let client = Client::local(Arc::clone(host.core()));
        let session = client
            .create_session(rpi_protocol::CreateSessionRequest {
                cwd: Some(root.path().to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();

        let mut app = App::init(
            client.clone(),
            "local".into(),
            root.path().to_string_lossy().into_owned(),
            None,
            session.clone(),
        )
        .await
        .unwrap();

        // 1. First event is stream.connected
        app.step_once().await.unwrap();
        assert_eq!(app.states[&app.current].session.model.id, "fixture-1");

        // 2. /model local/fixture-2 hot-switches the model while idle
        app.dispatch_action(Action::Submit("/model local/fixture-2".into()))
            .unwrap();
        while !app.operations.is_empty() {
            app.step_once().await.unwrap();
        }
        assert_eq!(app.states[&app.current].session.model.id, "fixture-2");

        // 3. /skill review src/lib.rs expands server-side and triggers write tool approval
        app.dispatch_action(Action::Submit("/skill review src/lib.rs".into()))
            .unwrap();
        while app.states[&app.current].pending_approvals.is_empty() {
            app.step_once().await.unwrap();
        }
        let apr_id = app.states[&app.current].pending_approvals[0].id.clone();

        // 4. Approval card reply allows tool execution and completes run
        app.dispatch_action(Action::Approve(
            apr_id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            },
        ))
        .unwrap();
        while app.states[&app.current].session.active_run_id.is_some()
            || !app.operations.is_empty()
            || !app.states[&app.current]
                .items
                .iter()
                .any(|item| matches!(item, Item::AssistantMessage { .. }))
        {
            app.step_once().await.unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(root.path().join("out.txt")).unwrap(),
            "approved"
        );
        assert!(app.states[&app.current].pending_approvals.is_empty());

        // 5. stream.resync_required triggers full auto-resync and restores items
        let current_id = app.current.clone();
        app.states.get_mut(&current_id).unwrap().items.clear();
        app.apply_event(ServerEvent::new(
            "evt_resync",
            Timestamp::now_utc(),
            current_id.clone(),
            Sequence::new(999),
            Sequence::new(999),
            ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::Lagged,
                current_event_seq: Sequence::new(999),
                current_record_seq: Sequence::new(999),
            },
        ));
        while !app.resyncs.is_empty() {
            app.step_once().await.unwrap();
        }
        assert!(
            !app.states[&current_id].items.is_empty(),
            "auto-resync restored committed items from server"
        );

        // 6. /fork switches to a new child session
        app.dispatch_action(Action::Submit("/fork".into())).unwrap();
        while app.current == current_id || !app.subscriptions.is_empty() || !app.resyncs.is_empty()
        {
            app.step_once().await.unwrap();
        }
        assert_ne!(app.current, current_id);
        assert_eq!(
            app.states[&app.current].session.origin.parent_session_id(),
            Some(&current_id)
        );

        let requests = mock_handle.join().unwrap();
        let user_text = requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .to_string();
        assert!(user_text.contains("EXPANDED_SKILL_BODY"));
        assert!(user_text.contains("src/lib.rs"));

        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn embedded_vs_remote_exit_semantics_differ_correctly() {
        let root = tempfile::tempdir().unwrap();
        // Remote server with a mock LLM that never finishes immediately
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let _mock = thread::spawn(move || {
            let _ = listener.accept();
            thread::sleep(Duration::from_secs(5));
        });

        let cfg = write_test_config(root.path(), &base_url);
        let host_cfg = rpi_config::HostConfig::load(None, Some(&cfg)).unwrap();
        let host = ServerHost::from_host_config(
            host_cfg,
            BootstrapOverrides {
                cwd: Some(root.path().to_path_buf()),
                session_dir: Some(root.path().join("sessions")),
                listen: Some("127.0.0.1:0".parse().unwrap()),
                ..BootstrapOverrides::default()
            },
        )
        .await
        .unwrap();
        let server = HttpServer::bind(Arc::clone(host.core())).await.unwrap();
        let addr = server.local_addr().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let _ = server
                .serve_with_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
        });

        // Remote client starts a run and disconnects (simulating TUI remote/attach exit)
        let remote = Client::connect(&addr, None).unwrap();
        let session = remote
            .create_session(rpi_protocol::CreateSessionRequest {
                cwd: Some(root.path().to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        let stream = remote.subscribe_session(&session.id, None).await.unwrap();
        let run = remote
            .start_run(
                &session.id,
                rpi_protocol::StartRunRequest {
                    input: rpi_protocol::Input::text("slow task"),
                    max_steps: None,
                    options: None,
                },
                None,
            )
            .await
            .unwrap();
        // Drop remote stream & client (remote exit does NOT cancel the run)
        drop(stream);
        let after_disconnect = remote.get_session(&session.id).await.unwrap();
        assert_eq!(after_disconnect.active_run_id, Some(run.id));

        // Embedded shutdown cancels and settles everything cleanly
        let _ = tx.send(());
        let _ = server_task.await;
        host.shutdown().await.unwrap();
    }
}
