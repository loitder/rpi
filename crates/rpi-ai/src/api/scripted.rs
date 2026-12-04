//! Deterministic adapter scripts; available only with the test-util feature.
use super::{ApiAdapter, ApiRequest, EventStream};
use crate::{error::GenerationError, model::ApiKind, stream::AdapterEvent};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
/// One scripted action, including explicit barriers and injected failures.
#[derive(Debug, Clone)]
pub enum ScriptStep {
    /// Emit one normalized event.
    Event(AdapterEvent),
    /// Emit a low-level terminal failure.
    Error(GenerationError),
    /// Await a cancellation-safe Tokio notification before proceeding.
    Barrier(Arc<tokio::sync::Notify>),
    /// Delay, useful with Tokio's paused clock.
    Delay(Duration),
}
/// FIFO scripts, shared between clones; requests are recorded only when polled.
#[derive(Debug, Clone)]
pub struct ScriptedAdapter {
    kind: ApiKind,
    scripts: Arc<Mutex<VecDeque<Vec<ScriptStep>>>>,
    requests: Arc<Mutex<Vec<ApiRequest>>>,
    calls: Arc<AtomicUsize>,
}
impl ScriptedAdapter {
    /// Creates a scripted protocol with one script per lazy request.
    pub fn new(kind: ApiKind, scripts: Vec<Vec<ScriptStep>>) -> Self {
        Self {
            kind,
            scripts: Arc::new(Mutex::new(scripts.into())),
            requests: Default::default(),
            calls: Default::default(),
        }
    }
    /// Number of requests actually started by polling.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    /// Clones received request snapshots for assertions. Debug redacts credentials.
    pub fn requests(&self) -> Vec<ApiRequest> {
        self.requests
            .lock()
            .expect("script request lock poisoned")
            .clone()
    }
}
impl ApiAdapter for ScriptedAdapter {
    fn kind(&self) -> ApiKind {
        self.kind
    }
    fn stream(&self, request: ApiRequest) -> EventStream {
        let adapter = self.clone();
        Box::pin(futures::stream::unfold(
            (adapter, Some(request), VecDeque::new(), false),
            |(adapter, request, mut steps, done)| async move {
                if done {
                    return None;
                }
                if let Some(request) = request {
                    adapter.calls.fetch_add(1, Ordering::SeqCst);
                    adapter
                        .requests
                        .lock()
                        .expect("script request lock poisoned")
                        .push(request);
                    steps = adapter
                        .scripts
                        .lock()
                        .expect("script queue lock poisoned")
                        .pop_front()
                        .unwrap_or_default()
                        .into();
                }
                loop {
                    match steps.pop_front()? {
                        ScriptStep::Event(event) => {
                            return Some((Ok(event), (adapter, None, steps, false)));
                        }
                        ScriptStep::Error(error) => {
                            return Some((Err(error), (adapter, None, steps, true)));
                        }
                        ScriptStep::Barrier(notify) => notify.notified().await,
                        ScriptStep::Delay(duration) => tokio::time::sleep(duration).await,
                    }
                }
            },
        ))
    }
}
