use super::{
    input::{Action, Editor},
    skills::Skills,
    terminal::Terminal,
    transcript::Transcript,
    view,
};
use crate::{
    app::Lifecycle,
    command::{self, Input, Outcome},
    output,
    sessions::Sessions,
};
use crossterm::event::EventStream;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use rpi_harness::{RuntimeEvent, SessionHandle, SessionView, Skill};
use rpi_protocol::{RunId, RunOutcome, RunResult, SessionId};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    process::ExitCode,
    time::Duration,
};
use tokio::{
    sync::{broadcast, watch},
    time::{self, Instant},
};

/// All input and event sources share a maximum rate of thirty frames per second.
const FRAME_INTERVAL: Duration = Duration::from_millis(34);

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
type Waits = FuturesUnordered<BoxFuture<'static, (SessionId, RunId, anyhow::Result<RunResult>)>>;
type Watches =
    FuturesUnordered<BoxFuture<'static, (SessionId, watch::Receiver<SessionView>, bool)>>;

pub(super) struct UiSession {
    pub snapshot: SessionView,
    pub approvals: super::approvals::Approvals,
    pub editor: Editor,
    pub transcript: Transcript,
    pub skills: Skills,
    pub unread: bool,
}

impl UiSession {
    fn input(&mut self, event: crossterm::event::Event) -> Action {
        if let Some(request) = self.snapshot.pending_approvals.first() {
            return self.approvals.event(&event, request);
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
        let action = self.editor.event(event);
        self.skills.sync(&self.editor);
        action
    }

    pub(super) fn new(snapshot: SessionView) -> Self {
        let mut transcript = Transcript::default();
        transcript.baseline(&snapshot);
        Self {
            snapshot,
            approvals: super::approvals::Approvals::default(),
            editor: Editor::default(),
            transcript,
            skills: Skills::default(),
            unread: false,
        }
    }
}

struct App {
    current: SessionId,
    states: BTreeMap<SessionId, UiSession>,
    skills: Vec<Skill>,
    operations: Operations,
    queue: VecDeque<(SessionId, Input)>,
    busy: BTreeSet<SessionId>,
    waits: Waits,
    tracked: BTreeSet<(SessionId, RunId)>,
    watches: Watches,
    events: broadcast::Receiver<RuntimeEvent>,
    events_open: bool,
    frames: Frames,
    exiting: Option<ExitCode>,
}

impl App {
    fn new(handle: &SessionHandle, skills: Vec<Skill>) -> Self {
        // Subscribe before taking the snapshot to establish an event baseline.
        let events = handle.subscribe();
        let current = handle.session_id().clone();
        let mut app = Self {
            current,
            states: BTreeMap::new(),
            skills,
            operations: Operations::new(),
            queue: VecDeque::new(),
            busy: BTreeSet::new(),
            waits: Waits::new(),
            tracked: BTreeSet::new(),
            watches: Watches::new(),
            events,
            events_open: true,
            frames: Frames::new(),
            exiting: None,
        };
        app.register(handle);
        app
    }

    fn register(&mut self, handle: &SessionHandle) {
        let id = handle.session_id().clone();
        if !self.states.contains_key(&id) {
            self.watch(id.clone(), handle.watch());
            let mut state = UiSession::new(handle.snapshot());
            state.skills = Skills::new(self.skills.clone());
            self.states.insert(id, state);
        }
        self.track(handle);
    }

    fn watch(&mut self, id: SessionId, mut receiver: watch::Receiver<SessionView>) {
        self.watches.push(
            async move {
                let open = receiver.changed().await.is_ok();
                (id, receiver, open)
            }
            .boxed(),
        );
    }

    fn track(&mut self, handle: &SessionHandle) {
        let active = handle.watch().borrow().active_run;
        if let Some(run_id) = active {
            self.track_run(handle, run_id);
        }
    }

    fn track_run(&mut self, handle: &SessionHandle, run_id: RunId) {
        let id = handle.session_id().clone();
        if self.tracked.insert((id.clone(), run_id)) {
            let handle = handle.clone();
            self.waits.push(
                async move { (id, run_id, handle.wait(run_id).await.map_err(Into::into)) }.boxed(),
            );
        }
    }

    fn enqueue(&mut self, id: SessionId, input: Input, lifecycle: &Lifecycle, sessions: &Sessions) {
        if input.exits() {
            self.exiting = Some(ExitCode::SUCCESS);
            self.frames.dirty = true;
            return;
        }
        // Cancellation is allowed to bypass a structural operation in progress.
        if input.cancels() || !self.busy.contains(&id) {
            self.start(id, input, lifecycle, sessions);
        } else {
            self.queue.push_back((id, input));
        }
    }

    fn start(&mut self, id: SessionId, input: Input, lifecycle: &Lifecycle, sessions: &Sessions) {
        let handle = sessions.handles[&id.0].clone();
        let source = sessions.source.clone();
        let runtime = lifecycle.runtime.clone();
        let serial = !input.cancels();
        if serial {
            self.busy.insert(id.clone());
        }
        self.operations.push(
            async move {
                let result = command::execute(&runtime, &source, &handle, input).await;
                // The completion carries whether it holds the per-session serial slot.
                (id, serial, result)
            }
            .boxed(),
        );
    }

    fn notice(&mut self, id: &SessionId, text: &str, sessions: &Sessions) {
        if let Some(state) = self.states.get_mut(id) {
            // A command can finish before its pending watch update is selected.
            let snapshot = sessions.handles[&id.0].snapshot();
            state.transcript.sync(&snapshot);
            state.snapshot = snapshot;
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
        sessions: &mut Sessions,
    ) -> anyhow::Result<()> {
        if serial {
            self.busy.remove(&id);
        }
        match result {
            Ok(Outcome::Switched(handle)) => {
                self.register(&handle);
                sessions
                    .handles
                    .insert(handle.session_id().to_string(), handle.clone());
                if id == self.current {
                    self.events = handle.subscribe();
                    self.events_open = true;
                    let snapshot = handle.snapshot();
                    self.current = handle.session_id().clone();
                    let state = self
                        .states
                        .get_mut(&self.current)
                        .expect("switched session registered");
                    state.transcript.baseline(&snapshot);
                    state.snapshot = snapshot;
                    state.unread = false;
                }
            }
            Ok(Outcome::Started { run_id, .. }) => {
                self.track_run(&sessions.handles[&id.0], run_id);
            }
            Ok(Outcome::Skills(skills)) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.transcript.leave_browse();
                    state.skills.open(skills);
                    state.unread |= id != self.current;
                }
            }
            Ok(result) => {
                for line in output::command_result(&result, false)? {
                    self.notice(&id, &line, sessions);
                }
            }
            Err(error) => {
                if !serial && let Some(state) = self.states.get_mut(&id) {
                    state.approvals.failed(format!("{error:#}"));
                }
                self.notice(&id, &format!("{error:#}"), sessions);
            }
        }
        self.frames.dirty = true;
        Ok(())
    }

    fn update(
        &mut self,
        id: SessionId,
        mut receiver: watch::Receiver<SessionView>,
        open: bool,
        sessions: &Sessions,
    ) {
        {
            let latest = receiver.borrow_and_update();
            let state = self
                .states
                .get_mut(&id)
                .expect("watched session registered");
            let changed = state.snapshot.record_seq != latest.record_seq
                || state.snapshot.active_run != latest.active_run
                || state.snapshot.status != latest.status
                || state.snapshot.pending_approvals != latest.pending_approvals;
            if changed {
                if id == self.current && state.snapshot.record_seq != latest.record_seq {
                    state.snapshot = latest.clone();
                } else {
                    state.snapshot.status = latest.status;
                    state.snapshot.record_seq = latest.record_seq;
                    state.snapshot.active_run = latest.active_run;
                    state.snapshot.last_run.clone_from(&latest.last_run);
                    state.snapshot.error.clone_from(&latest.error);
                    state
                        .snapshot
                        .pending_approvals
                        .clone_from(&latest.pending_approvals);
                }
                state.transcript.sync(&latest);
                state.unread |= id != self.current;
                self.frames.dirty = true;
            }
            state.snapshot.event_seq = latest.event_seq;
        }
        self.track(&sessions.handles[&id.0]);
        if open {
            self.watch(id, receiver);
        }
    }

    fn complete_run(
        &mut self,
        id: SessionId,
        run_id: RunId,
        result: anyhow::Result<RunResult>,
        sessions: &Sessions,
    ) {
        let state = self.states.get_mut(&id).expect("run session registered");
        let snapshot = sessions.handles[&id.0].snapshot();
        state.transcript.sync(&snapshot);
        state.snapshot = snapshot;
        state.transcript.settled(run_id);
        state.unread |= id != self.current;
        self.frames.dirty = true;
        match result {
            Ok(result) => {
                if result.outcome != RunOutcome::Completed {
                    self.notice(
                        &id,
                        &format!("Run {} {:?}", run_id.0, result.outcome),
                        sessions,
                    );
                }
                if let Some(error) = result.error {
                    self.notice(&id, &error, sessions);
                }
            }
            Err(error) => self.notice(&id, &format!("{error:#}"), sessions),
        }
    }

    fn event(
        &mut self,
        event: Result<RuntimeEvent, broadcast::error::RecvError>,
        sessions: &Sessions,
    ) {
        let state = self
            .states
            .get_mut(&self.current)
            .expect("current session registered");
        let handle = &sessions.handles[&self.current.0];
        let receiver = handle.watch();
        let snapshot = receiver.borrow();
        if state.snapshot.record_seq != snapshot.record_seq {
            state.snapshot = snapshot.clone();
        } else {
            state.snapshot.status = snapshot.status;
            state.snapshot.active_run = snapshot.active_run;
        }
        match event {
            Ok(event) => state.transcript.event(&event, &snapshot),
            Err(broadcast::error::RecvError::Lagged(_)) => state.transcript.lagged(&snapshot),
            Err(broadcast::error::RecvError::Closed) => {
                self.events_open = false;
            }
        }
        self.frames.dirty = true;
    }
}

pub(crate) async fn run(
    lifecycle: &mut Lifecycle,
    sessions: &mut Sessions,
    handle: SessionHandle,
) -> anyhow::Result<ExitCode> {
    let mut terminal = Terminal::enter()?;
    let mut app = App::new(&handle, sessions.source.resources.skills.clone());
    let result = drive(&mut terminal, &mut app, lifecycle, sessions).await;
    let mut failure = None;
    let mut drawing = result.is_ok();
    if !drawing {
        terminal.restore();
    }
    let model = sessions.source.model.key.id.clone();
    app.frames.dirty = true;
    // Finish accepted operations before shutting down the host, including session
    // creation. Keep presenting Closing while slow resource operations complete.
    while !app.operations.is_empty() {
        tokio::select! {
            Some((id, serial, result)) = app.operations.next() => {
                if let Err(error) = app.complete(id, serial, result, sessions) { failure.get_or_insert(error); }
            }
            Some((id, receiver, open)) = app.watches.next() => app.update(id, receiver, open, sessions),
            Some((id, run_id, result)) = app.waits.next() => app.complete_run(id, run_id, result, sessions),
            event = app.events.recv(), if app.events_open => app.event(event, sessions),
            _ = time::sleep_until(app.frames.deadline), if drawing && app.frames.dirty => {
                closing_frame(&mut terminal, &mut app, &model, &mut drawing, &mut failure);
            }
        }
    }
    if drawing && app.frames.dirty {
        time::sleep_until(app.frames.deadline).await;
        closing_frame(&mut terminal, &mut app, &model, &mut drawing, &mut failure);
    }
    let shutdown = lifecycle.shutdown();
    tokio::pin!(shutdown);
    let shutdown = loop {
        tokio::select! {
            result = &mut shutdown => break result,
            Some((id, receiver, open)) = app.watches.next() => app.update(id, receiver, open, sessions),
            Some((id, run_id, result)) = app.waits.next() => app.complete_run(id, run_id, result, sessions),
            event = app.events.recv(), if app.events_open => app.event(event, sessions),
            _ = time::sleep_until(app.frames.deadline), if drawing && app.frames.dirty => {
                closing_frame(&mut terminal, &mut app, &model, &mut drawing, &mut failure);
            }
        }
    };
    while let Some((id, run_id, result)) = app.waits.next().await {
        app.complete_run(id, run_id, result, sessions);
    }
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
    model: &str,
    drawing: &mut bool,
    failure: &mut Option<anyhow::Error>,
) {
    if let Err(error) = app.frames.draw(&mut terminal.inner, |frame| {
        view::draw(frame, &app.current, &mut app.states, model, true)
    }) {
        terminal.restore();
        *drawing = false;
        failure.get_or_insert(error.into());
    }
    app.frames.dirty = false;
}

async fn drive(
    terminal: &mut Terminal,
    app: &mut App,
    lifecycle: &Lifecycle,
    sessions: &mut Sessions,
) -> anyhow::Result<ExitCode> {
    let mut input = EventStream::new();
    let model = sessions.source.model.key.id.clone();
    app.frames.draw(&mut terminal.inner, |frame| {
        view::draw(frame, &app.current, &mut app.states, &model, false)
    })?;
    loop {
        if let Some(code) = app.exiting {
            return Ok(code);
        }
        // Commands waiting for a session slot stay ordered for that session.
        if let Some(index) = app.queue.iter().position(|(id, _)| !app.busy.contains(id)) {
            let (id, input) = app.queue.remove(index).expect("queued command exists");
            app.start(id, input, lifecycle, sessions);
        }
        tokio::select! {
            Some((id, serial, result)) = app.operations.next() => app.complete(id, serial, result, sessions)?,
            Some((id, receiver, open)) = app.watches.next() => app.update(id, receiver, open, sessions),
            Some((id, run_id, result)) = app.waits.next() => {
                app.complete_run(id, run_id, result, sessions);
            }
            received = tokio::signal::ctrl_c() => { received?; cancel(app, lifecycle, sessions)?; }
            event = input.next() => {
                let action = match event {
                    Some(Ok(event)) => app.states.get_mut(&app.current).expect("current session registered").input(event),
                    Some(Err(error)) => return Err(error.into()),
                    None => Action::Exit,
                };
                let changed = action != Action::None;
                match action {
                    Action::Approve(response) => {
                        let handle = sessions.handles[&app.current.0].clone();
                        let id = app.current.clone();
                        app.operations.push(async move { let request_id = response.request_id.clone(); let result = handle.respond_approval(response).await.map(|_| Outcome::ApprovalResponded(request_id)).map_err(Into::into); (id, false, result) }.boxed());
                    }
                    Action::Cancel => cancel(app, lifecycle, sessions)?,
                    Action::Exit => app.exiting = Some(ExitCode::SUCCESS),
                    Action::Submit(line) => match Input::parse(&line) {
                        Ok(input) => app.enqueue(app.current.clone(), input, lifecycle, sessions),
                        Err(error) => app.notice(&app.current.clone(), &format!("{error:#}"), sessions),
                    },
                    Action::NewSession => app.enqueue(app.current.clone(), Input::parse("/new")?, lifecycle, sessions),
                    Action::NextSession => {
                        let ids: Vec<_> = app.states.keys().collect();
                        let index = ids.iter().position(|id| **id == app.current).unwrap_or(0);
                        let next = ids[(index + 1) % ids.len()];
                        let input = Input::parse(&format!("/resume {next}"))?;
                        app.enqueue(app.current.clone(), input, lifecycle, sessions);
                    }
                    Action::ScrollUp | Action::ScrollDown => app.states.get_mut(&app.current).expect("current session registered").transcript.scroll(action == Action::ScrollUp),
                    Action::ScrollLines(rows) => app.states.get_mut(&app.current).expect("current session registered").transcript.scroll_lines(rows),
                    Action::ToggleBrowse => app.states.get_mut(&app.current).expect("current session registered").transcript.toggle_browse(),
                    Action::LeaveBrowse => app.states.get_mut(&app.current).expect("current session registered").transcript.leave_browse(),
                    Action::SelectTool(direction) => app.states.get_mut(&app.current).expect("current session registered").transcript.select_tool(direction),
                    Action::ToggleTool => app.states.get_mut(&app.current).expect("current session registered").transcript.toggle_selected(),
                    Action::ToggleDetails => app.states.get_mut(&app.current).expect("current session registered").transcript.toggle_details(),
                    Action::Click(column, row) => app.states.get_mut(&app.current).expect("current session registered").transcript.click(column, row),
                    Action::Changed | Action::None => {}
                }
                if changed { app.frames.dirty = true; }
            }
            event = app.events.recv(), if app.events_open => app.event(event, sessions),
            _ = time::sleep_until(app.frames.deadline), if app.frames.dirty => {
                app.frames.draw(&mut terminal.inner, |frame| view::draw(frame, &app.current, &mut app.states, &model, false))?;
            }
        }
    }
}

fn cancel(app: &mut App, lifecycle: &Lifecycle, sessions: &Sessions) -> anyhow::Result<()> {
    if sessions.handles[&app.current.0]
        .snapshot()
        .pending_approvals
        .is_empty()
        && app
            .states
            .get_mut(&app.current)
            .expect("current session registered")
            .skills
            .close()
    {
        app.frames.dirty = true;
        return Ok(());
    }
    if sessions.handles[&app.current.0]
        .watch()
        .borrow()
        .active_run
        .is_some()
    {
        app.enqueue(
            app.current.clone(),
            Input::parse("/cancel")?,
            lifecycle,
            sessions,
        );
        app.notice(
            &app.current.clone(),
            "Cancelling; waiting for tools to settle...",
            sessions,
        );
    } else {
        app.exiting = Some(ExitCode::from(130));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionSource;
    use rpi_ai::{ApiKind, Auth, Client, Model, ProviderOptions};
    use rpi_harness::{ResourceCatalog, SessionOptions, WorkspaceOptions};
    use std::sync::Arc;

    #[test]
    fn browsing_tools_preserves_the_editor_draft_and_keeps_global_shortcuts() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut state = UiSession::new(crate::tui::transcript::fixture());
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
        eprintln!(
            "1000 ready updates: 1 merged frame in 34ms; idle 300ms: 0 draws (virtual clock)"
        );
    }

    #[tokio::test]
    async fn late_completions_keep_their_session_and_serial_slot() {
        let root = tempfile::tempdir().unwrap();
        let mut model = Model::new("local", "fixture", ApiKind::OpenAiChat);
        model.capabilities.tool_calling = true;
        let client = Client::builder()
            .provider(ProviderOptions::new(
                "local",
                "http://127.0.0.1:1",
                Auth::None,
            ))
            .model(model.clone())
            .build()
            .unwrap();
        let mut lifecycle = Lifecycle::default();
        let options = SessionOptions {
            workspace: WorkspaceOptions::new(root.path()),
            ..SessionOptions::new(client.clone(), model.clone())
        };
        let first = lifecycle
            .runtime
            .create_session(options.clone())
            .await
            .unwrap();
        let second = lifecycle.runtime.create_session(options).await.unwrap();
        let mut sessions = Sessions {
            source: Arc::new(SessionSource {
                approval: rpi_harness::ApprovalOptions::default(),
                client,
                model,
                settings: WorkspaceOptions::new(root.path()),
                directory: root.path().into(),
                resources: ResourceCatalog::default(),
            }),
            handles: BTreeMap::from([
                (first.session_id().to_string(), first.clone()),
                (second.session_id().to_string(), second.clone()),
            ]),
        };
        let mut app = App::new(&first, Vec::new());
        app.complete(
            first.session_id().clone(),
            true,
            Ok(Outcome::Switched(second.clone())),
            &mut sessions,
        )
        .unwrap();
        app.states
            .get_mut(second.session_id())
            .unwrap()
            .editor
            .event(crossterm::event::Event::Paste("second draft".into()));
        app.busy.insert(first.session_id().clone());
        app.complete(
            first.session_id().clone(),
            false,
            Ok(Outcome::Cancelled(RunId(1))),
            &mut sessions,
        )
        .unwrap();
        assert!(
            app.busy.contains(first.session_id()),
            "cancel must not release a structural operation's serial slot"
        );
        app.complete(
            first.session_id().clone(),
            true,
            Ok(Outcome::Switched(first.clone())),
            &mut sessions,
        )
        .unwrap();
        assert_eq!(
            &app.current,
            second.session_id(),
            "a late switch result cannot replace the foreground session"
        );
        app.states.get_mut(first.session_id()).unwrap().unread = false;
        app.complete_run(
            first.session_id().clone(),
            RunId(1),
            Ok(RunResult {
                run_id: RunId(1),
                outcome: rpi_protocol::RunOutcome::Completed,
                text: String::new(),
                error: None,
                model_requests: 1,
            }),
            &sessions,
        );
        assert!(app.states[first.session_id()].unread);
        assert!(!app.states[second.session_id()].unread);
        assert_eq!(
            app.states[second.session_id()].editor.area.lines(),
            ["second draft"]
        );
        app.frames.dirty = false;
        app.complete_run(
            second.session_id().clone(),
            RunId(1),
            Ok(RunResult {
                run_id: RunId(1),
                outcome: rpi_protocol::RunOutcome::Completed,
                text: String::new(),
                error: None,
                model_requests: 1,
            }),
            &sessions,
        );
        assert!(app.frames.dirty, "completion must redraw the settled state");
        assert!(
            !app.states[second.session_id()]
                .transcript
                .has_temporary_content(),
            "successful completion must not append a run status to the conversation"
        );
        assert!(!app.states[second.session_id()].unread);
        app.complete(
            first.session_id().clone(),
            true,
            Ok(Outcome::Skills(super::super::skills::fixture())),
            &mut sessions,
        )
        .unwrap();
        assert!(app.states[first.session_id()].skills.panel_open());
        assert!(!app.states[second.session_id()].skills.panel_open());
        assert_eq!(
            app.states[second.session_id()].editor.area.lines(),
            ["second draft"]
        );
        app.current = first.session_id().clone();
        cancel(&mut app, &lifecycle, &sessions).unwrap();
        assert!(!app.states[first.session_id()].skills.panel_open());
        assert!(
            app.exiting.is_none(),
            "Ctrl+C closes the panel before idle exit"
        );
        lifecycle.shutdown().await.unwrap();
    }

    #[test]
    fn skill_panel_and_completion_take_priority_over_history_without_sending() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut state = UiSession::new(crate::tui::transcript::fixture());
        state.skills = Skills::new(crate::tui::skills::fixture());
        state.input(Event::Paste("previous prompt".into()));
        state.input(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        state.input(Event::Paste("/skill rust-".into()));
        assert_eq!(
            state.input(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))),
            Action::Changed
        );
        assert_eq!(
            state.input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))),
            Action::Changed
        );
        assert_eq!(state.editor.area.lines(), ["/skill rust-port "]);
        state.skills.open(crate::tui::skills::fixture());
        state.input(Event::Paste("rust-review".into()));
        assert_eq!(
            state.input(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))),
            Action::NextSession
        );
        assert!(state.skills.panel_open());
        assert_eq!(state.editor.area.lines(), ["/skill rust-port "]);
        state.input(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.editor.area.lines(), ["/skill rust-review "]);
        assert_eq!(
            state.input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))),
            Action::Submit("/skill rust-review ".into())
        );
    }
}
