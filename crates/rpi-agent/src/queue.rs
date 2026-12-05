use crate::{AgentMessage, BoxFuture};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// How many queued messages are consumed at one scheduling boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QueueMode {
    /// Consume one FIFO entry.
    #[default]
    OneAtATime,
    /// Drain all entries currently queued.
    All,
}
/// Independent steering and follow-up queues; idle enqueueing never starts a run.
#[derive(Debug, Clone, Default)]
pub struct PendingMessages {
    steering: VecDeque<AgentMessage>,
    follow_up: VecDeque<AgentMessage>,
    steering_mode: QueueMode,
    follow_up_mode: QueueMode,
}
impl PendingMessages {
    /// Creates empty queues, each consuming one message at a time.
    pub fn new() -> Self {
        Self::default()
    }
    /// Selects consumption policy for each queue independently.
    pub fn with_modes(steering: QueueMode, follow_up: QueueMode) -> Self {
        Self {
            steering_mode: steering,
            follow_up_mode: follow_up,
            ..Self::default()
        }
    }
    /// Adds an instruction for the next boundary after the complete tool batch.
    pub fn steer(&mut self, message: AgentMessage) {
        self.steering.push_back(message);
    }
    /// Adds input for when steering and automatic tool continuation are exhausted.
    pub fn follow_up(&mut self, message: AgentMessage) {
        self.follow_up.push_back(message);
    }
    /// Number of pending steering entries.
    pub fn steering_len(&self) -> usize {
        self.steering.len()
    }
    /// Number of pending follow-up entries.
    pub fn follow_up_len(&self) -> usize {
        self.follow_up.len()
    }
    /// Removes pending inputs, preserving the consumption policies.
    pub fn clear(&mut self) {
        self.steering.clear();
        self.follow_up.clear();
    }
    fn take(queue: &mut VecDeque<AgentMessage>, mode: QueueMode) -> Vec<AgentMessage> {
        match mode {
            QueueMode::OneAtATime => queue.pop_front().into_iter().collect(),
            QueueMode::All => queue.drain(..).collect(),
        }
    }
}
/// Nonblocking asynchronous input source for the low-level loop.
///
/// Each method returns the currently available batch or an empty vector. Sources
/// should not wait for future input; a run ends once no work remains.
pub trait QueueSource: Send + Sync {
    /// Takes the currently available steering batch.
    fn take_steering(&self) -> BoxFuture<'_, Vec<AgentMessage>>;
    /// Takes the currently available follow-up batch.
    fn take_follow_up(&self) -> BoxFuture<'_, Vec<AgentMessage>>;
}
/// An empty source for standalone loops without interactive input.
impl QueueSource for () {
    fn take_steering(&self) -> BoxFuture<'_, Vec<AgentMessage>> {
        Box::pin(async { Vec::new() })
    }
    fn take_follow_up(&self) -> BoxFuture<'_, Vec<AgentMessage>> {
        Box::pin(async { Vec::new() })
    }
}
/// Cloneable input handle, usable while the agent's run future is borrowed.
#[derive(Debug, Clone, Default)]
pub struct AgentHandle(Arc<Mutex<PendingMessages>>);
impl AgentHandle {
    /// Creates a handle with the supplied queue policies and contents.
    pub fn new(pending: PendingMessages) -> Self {
        Self(Arc::new(Mutex::new(pending)))
    }
    /// Enqueues steering without interrupting an in-flight tool batch.
    pub fn steer(&self, message: AgentMessage) {
        self.0.lock().expect("agent queues poisoned").steer(message);
    }
    /// Enqueues follow-up without starting an idle agent.
    pub fn follow_up(&self, message: AgentMessage) {
        self.0
            .lock()
            .expect("agent queues poisoned")
            .follow_up(message);
    }
    /// Returns an owned queue snapshot.
    pub fn pending(&self) -> PendingMessages {
        self.0.lock().expect("agent queues poisoned").clone()
    }
    /// Changes consumption modes without disturbing queued input.
    pub fn set_modes(&self, steering: QueueMode, follow_up: QueueMode) {
        let mut pending = self.0.lock().expect("agent queues poisoned");
        pending.steering_mode = steering;
        pending.follow_up_mode = follow_up;
    }
    /// Clears both input queues.
    pub fn clear(&self) {
        self.0.lock().expect("agent queues poisoned").clear();
    }
}
impl QueueSource for AgentHandle {
    fn take_steering(&self) -> BoxFuture<'_, Vec<AgentMessage>> {
        Box::pin(async {
            let mut p = self.0.lock().expect("agent queues poisoned");
            let mode = p.steering_mode;
            PendingMessages::take(&mut p.steering, mode)
        })
    }
    fn take_follow_up(&self) -> BoxFuture<'_, Vec<AgentMessage>> {
        Box::pin(async {
            let mut p = self.0.lock().expect("agent queues poisoned");
            let mode = p.follow_up_mode;
            PendingMessages::take(&mut p.follow_up, mode)
        })
    }
}
