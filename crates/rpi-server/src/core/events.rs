//! Event fan-out hub, per-session bounded replay ring buffer, zero-race SSE anchors, and lag detection.

use crate::core::approvals::ApprovalIndex;
use futures::{Stream, stream};
use rpi_harness::SessionHandle;
use rpi_protocol::{ResyncReason, Sequence, ServerEvent, ServerEventPayload, SessionId, Timestamp};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;

static SERVER_EVENT_COUNTER: AtomicU64 = AtomicU64::new(1);

fn fresh_server_event_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = SERVER_EVENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("evt_srv_{millis:x}_{seq}")
}

/// Boxed, transport-independent stream of [`ServerEvent`]s yielded to SSE or RPC subscribers.
pub type EventStream = Pin<Box<dyn Stream<Item = ServerEvent> + Send>>;

struct SubscriberGuard {
    counter: Arc<AtomicUsize>,
    activity: Option<Arc<Mutex<Instant>>>,
}

impl SubscriberGuard {
    fn new(counter: Arc<AtomicUsize>, activity: Option<Arc<Mutex<Instant>>>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        if let Some(activity) = &activity {
            *activity.lock().expect("activity clock lock poisoned") = Instant::now();
        }
        Self { counter, activity }
    }
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
        if let Some(activity) = &self.activity {
            *activity.lock().expect("activity clock lock poisoned") = Instant::now();
        }
    }
}

struct SessionEventChannel {
    tx: broadcast::Sender<ServerEvent>,
    replay: Mutex<VecDeque<ServerEvent>>,
    replay_capacity: usize,
    subscribers: Arc<AtomicUsize>,
    last_activity: Arc<Mutex<Instant>>,
}

impl SessionEventChannel {
    fn new(replay_capacity: usize, channel_capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(channel_capacity);
        Self {
            tx,
            replay: Mutex::new(VecDeque::with_capacity(replay_capacity)),
            replay_capacity,
            subscribers: Arc::new(AtomicUsize::new(0)),
            last_activity: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn record_and_broadcast(&self, event: ServerEvent) {
        *self
            .last_activity
            .lock()
            .expect("activity clock lock poisoned") = Instant::now();
        {
            let mut buf = self.replay.lock().expect("replay buffer lock poisoned");
            if buf.len() >= self.replay_capacity {
                buf.pop_front();
            }
            buf.push_back(event.clone());
        }
        let _ = self.tx.send(event);
    }

    fn replay_after(&self, last_event_id: &str) -> Option<(Vec<ServerEvent>, Sequence)> {
        let buf = self.replay.lock().expect("replay buffer lock poisoned");
        let pos = buf.iter().position(|ev| ev.event_id == last_event_id)?;
        let last_seen_seq = buf[pos].event_seq;
        let missed: Vec<ServerEvent> = buf.iter().skip(pos + 1).cloned().collect();
        let high_water = missed.last().map_or(last_seen_seq, |ev| ev.event_seq);
        Some((missed, high_water))
    }

    fn touch(&self) {
        *self
            .last_activity
            .lock()
            .expect("activity clock lock poisoned") = Instant::now();
    }

    fn idle_elapsed(&self) -> Duration {
        self.last_activity
            .lock()
            .expect("activity clock lock poisoned")
            .elapsed()
    }
}

/// Transport-independent event hub managing per-session replay buffers and multi-session fan-out.
pub struct EventHub {
    replay_capacity: usize,
    channel_capacity: usize,
    global_tx: broadcast::Sender<ServerEvent>,
    global_subscribers: Arc<AtomicUsize>,
    sessions: Arc<RwLock<HashMap<SessionId, Arc<SessionEventChannel>>>>,
}

impl std::fmt::Debug for EventHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventHub")
            .field("replay_capacity", &self.replay_capacity)
            .field("channel_capacity", &self.channel_capacity)
            .field(
                "global_subscribers",
                &self.global_subscribers.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl EventHub {
    /// Creates a new event hub with bounded per-session replay and broadcast capacities.
    #[must_use]
    pub fn new(replay_capacity: usize, channel_capacity: usize) -> Self {
        let (global_tx, _) = broadcast::channel(channel_capacity);
        Self {
            replay_capacity: replay_capacity.max(1),
            channel_capacity: channel_capacity.max(1),
            global_tx,
            global_subscribers: Arc::new(AtomicUsize::new(0)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Attaches a newly created or opened [`SessionHandle`] to the hub and starts its bridge task.
    pub fn attach_session(&self, handle: &SessionHandle, approvals: Arc<ApprovalIndex>) {
        let session_id = handle.session_id().clone();
        let channel = Arc::new(SessionEventChannel::new(
            self.replay_capacity,
            self.channel_capacity,
        ));
        self.sessions
            .write()
            .expect("event hub sessions lock poisoned")
            .insert(session_id.clone(), Arc::clone(&channel));

        let mut source = handle.subscribe();
        let global_tx = self.global_tx.clone();
        let sessions = Arc::clone(&self.sessions);

        tokio::spawn(async move {
            loop {
                match source.recv().await {
                    Ok(event) => {
                        let is_closed =
                            matches!(event.payload, ServerEventPayload::SessionClosed { .. });
                        if let ServerEventPayload::ApprovalRequested { ref approval } =
                            event.payload
                        {
                            approvals.insert(approval.id.clone(), event.session_id.clone());
                        }
                        channel.record_and_broadcast(event.clone());
                        let _ = global_tx.send(event);
                        if is_closed {
                            approvals.remove_session(&session_id);
                            sessions
                                .write()
                                .expect("event hub sessions lock poisoned")
                                .remove(&session_id);
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            session_id = %session_id,
                            skipped,
                            "event hub bridge lagged behind session owner"
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        approvals.remove_session(&session_id);
                        sessions
                            .write()
                            .expect("event hub sessions lock poisoned")
                            .remove(&session_id);
                        break;
                    }
                }
            }
        });
    }

    /// Removes a session's event channel from the hub immediately (used during explicit close).
    pub fn detach_session(&self, session_id: &SessionId) {
        self.sessions
            .write()
            .expect("event hub sessions lock poisoned")
            .remove(session_id);
    }

    /// Updates the session's last-activity timestamp (for idle-unload tracking).
    pub fn touch_activity(&self, session_id: &SessionId) {
        if let Some(channel) = self
            .sessions
            .read()
            .expect("event hub sessions lock poisoned")
            .get(session_id)
        {
            channel.touch();
        }
    }

    /// Returns the number of active subscribers observing `session_id` (direct + global).
    #[must_use]
    pub fn active_subscribers(&self, session_id: &SessionId) -> usize {
        let direct = self
            .sessions
            .read()
            .expect("event hub sessions lock poisoned")
            .get(session_id)
            .map_or(0, |ch| ch.subscribers.load(Ordering::SeqCst));
        direct + self.global_subscribers.load(Ordering::SeqCst)
    }

    /// Returns how long `session_id` has been inactive since its last event or subscriber activity.
    #[must_use]
    pub fn idle_elapsed(&self, session_id: &SessionId) -> Option<Duration> {
        self.sessions
            .read()
            .expect("event hub sessions lock poisoned")
            .get(session_id)
            .map(|ch| ch.idle_elapsed())
    }

    /// Establishes a zero-race subscription for a single loaded session.
    ///
    /// Guarantees:
    /// 1. Subscribes to the broadcast channel before reading the authoritative snapshot;
    /// 2. Always emits `stream.connected` as the first frame;
    /// 3. Replays missed frames when `last_event_id` hits the replay ring buffer, or emits
    ///    `stream.resync_required (cursor_expired)` when it has been evicted or is unknown;
    /// 4. Deduplicates live frames `<= high_water` and emits `stream.resync_required (lagged)`
    ///    without ever blocking the producer or other subscribers.
    pub fn subscribe_session(
        &self,
        handle: &SessionHandle,
        last_event_id: Option<&str>,
    ) -> EventStream {
        let session_id = handle.session_id().clone();
        let channel = self
            .sessions
            .read()
            .expect("event hub sessions lock poisoned")
            .get(&session_id)
            .cloned()
            .unwrap_or_else(|| {
                Arc::new(SessionEventChannel::new(
                    self.replay_capacity,
                    self.channel_capacity,
                ))
            });

        let guard = SubscriberGuard::new(
            Arc::clone(&channel.subscribers),
            Some(Arc::clone(&channel.last_activity)),
        );
        // Step 1: subscribe to broadcast channel BEFORE taking authoritative snapshot.
        let rx = channel.tx.subscribe();

        // Step 2: snapshot authoritative Session + pendingApprovals.
        let view = handle.snapshot();
        let anchor_event_seq = view.session.event_seq.unwrap_or(Sequence::ZERO);
        let anchor_record_seq = view.session.record_seq;

        let mut prelude = VecDeque::new();
        prelude.push_back(ServerEvent::new(
            fresh_server_event_id(),
            Timestamp::now_utc(),
            view.session.id.clone(),
            anchor_event_seq,
            anchor_record_seq,
            ServerEventPayload::StreamConnected {
                session: Box::new(view.session),
                pending_approvals: view.pending_approvals,
            },
        ));

        let high_water = if let Some(last_id) = last_event_id {
            if let Some((missed, replayed_seq)) = channel.replay_after(last_id) {
                for ev in missed {
                    prelude.push_back(ev);
                }
                replayed_seq
            } else {
                prelude.push_back(ServerEvent::new(
                    fresh_server_event_id(),
                    Timestamp::now_utc(),
                    session_id.clone(),
                    anchor_event_seq,
                    anchor_record_seq,
                    ServerEventPayload::StreamResyncRequired {
                        reason: ResyncReason::CursorExpired,
                        current_event_seq: anchor_event_seq,
                        current_record_seq: anchor_record_seq,
                    },
                ));
                anchor_event_seq
            }
        } else {
            anchor_event_seq
        };

        struct SingleState {
            prelude: VecDeque<ServerEvent>,
            rx: broadcast::Receiver<ServerEvent>,
            handle: SessionHandle,
            session_id: SessionId,
            high_water: Sequence,
            _guard: SubscriberGuard,
        }

        let state = SingleState {
            prelude,
            rx,
            handle: handle.clone(),
            session_id,
            high_water,
            _guard: guard,
        };

        Box::pin(stream::unfold(state, |mut state| async move {
            if let Some(event) = state.prelude.pop_front() {
                return Some((event, state));
            }
            loop {
                match state.rx.recv().await {
                    Ok(event) => {
                        if event.event_seq > state.high_water {
                            state.high_water = event.event_seq;
                            return Some((event, state));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let snap = state.handle.snapshot();
                        let current_event_seq = snap.session.event_seq.unwrap_or(state.high_water);
                        let current_record_seq = snap.session.record_seq;
                        let resync = ServerEvent::new(
                            fresh_server_event_id(),
                            Timestamp::now_utc(),
                            state.session_id.clone(),
                            current_event_seq,
                            current_record_seq,
                            ServerEventPayload::StreamResyncRequired {
                                reason: ResyncReason::Lagged,
                                current_event_seq,
                                current_record_seq,
                            },
                        );
                        return Some((resync, state));
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }))
    }

    /// Establishes a zero-race global multi-session subscription optionally filtered to `filter`.
    pub fn subscribe_global(
        &self,
        handles: Vec<SessionHandle>,
        filter: BTreeSet<SessionId>,
        last_event_id: Option<&str>,
    ) -> EventStream {
        let guard = SubscriberGuard::new(Arc::clone(&self.global_subscribers), None);
        // Step 1: subscribe to global broadcast channel BEFORE snapshotting sessions.
        let rx = self.global_tx.subscribe();

        let matching_handles: Vec<SessionHandle> = handles
            .into_iter()
            .filter(|h| filter.is_empty() || filter.contains(h.session_id()))
            .collect();

        let mut prelude = VecDeque::new();
        let mut high_water: BTreeMap<SessionId, Sequence> = BTreeMap::new();
        let mut handle_map: BTreeMap<SessionId, SessionHandle> = BTreeMap::new();

        for handle in matching_handles {
            let sid = handle.session_id().clone();
            let view = handle.snapshot();
            let anchor_event_seq = view.session.event_seq.unwrap_or(Sequence::ZERO);
            let anchor_record_seq = view.session.record_seq;
            prelude.push_back(ServerEvent::new(
                fresh_server_event_id(),
                Timestamp::now_utc(),
                sid.clone(),
                anchor_event_seq,
                anchor_record_seq,
                ServerEventPayload::StreamConnected {
                    session: Box::new(view.session),
                    pending_approvals: view.pending_approvals,
                },
            ));
            high_water.insert(sid.clone(), anchor_event_seq);
            handle_map.insert(sid, handle);
        }

        if let Some(last_id) = last_event_id {
            let mut found = false;
            let channels = self
                .sessions
                .read()
                .expect("event hub sessions lock poisoned");
            for (sid, handle) in &handle_map {
                if let Some(channel) = channels.get(sid)
                    && let Some((missed, replayed_seq)) = channel.replay_after(last_id)
                {
                    found = true;
                    for ev in missed {
                        prelude.push_back(ev);
                    }
                    high_water.insert(sid.clone(), replayed_seq);
                    let _ = handle;
                    break;
                }
            }
            drop(channels);
            if !found {
                for (sid, handle) in &handle_map {
                    let snap = handle.snapshot();
                    let cur_ev = snap.session.event_seq.unwrap_or(Sequence::ZERO);
                    let cur_rec = snap.session.record_seq;
                    prelude.push_back(ServerEvent::new(
                        fresh_server_event_id(),
                        Timestamp::now_utc(),
                        sid.clone(),
                        cur_ev,
                        cur_rec,
                        ServerEventPayload::StreamResyncRequired {
                            reason: ResyncReason::CursorExpired,
                            current_event_seq: cur_ev,
                            current_record_seq: cur_rec,
                        },
                    ));
                }
            }
        }

        struct GlobalState {
            prelude: VecDeque<ServerEvent>,
            rx: broadcast::Receiver<ServerEvent>,
            filter: BTreeSet<SessionId>,
            high_water: BTreeMap<SessionId, Sequence>,
            handles: BTreeMap<SessionId, SessionHandle>,
            _guard: SubscriberGuard,
        }

        let state = GlobalState {
            prelude,
            rx,
            filter,
            high_water,
            handles: handle_map,
            _guard: guard,
        };

        Box::pin(stream::unfold(state, |mut state| async move {
            if let Some(event) = state.prelude.pop_front() {
                return Some((event, state));
            }
            loop {
                match state.rx.recv().await {
                    Ok(event) => {
                        if !state.filter.is_empty() && !state.filter.contains(&event.session_id) {
                            continue;
                        }
                        let entry = state
                            .high_water
                            .entry(event.session_id.clone())
                            .or_insert(Sequence::ZERO);
                        if event.event_seq > *entry {
                            *entry = event.event_seq;
                            return Some((event, state));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let mut emitted = VecDeque::new();
                        for (sid, handle) in &state.handles {
                            let snap = handle.snapshot();
                            let cur_ev = snap.session.event_seq.unwrap_or(Sequence::ZERO);
                            let cur_rec = snap.session.record_seq;
                            emitted.push_back(ServerEvent::new(
                                fresh_server_event_id(),
                                Timestamp::now_utc(),
                                sid.clone(),
                                cur_ev,
                                cur_rec,
                                ServerEventPayload::StreamResyncRequired {
                                    reason: ResyncReason::Lagged,
                                    current_event_seq: cur_ev,
                                    current_record_seq: cur_rec,
                                },
                            ));
                        }
                        if let Some(first) = emitted.pop_front() {
                            state.prelude.extend(emitted);
                            return Some((first, state));
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }))
    }
}
