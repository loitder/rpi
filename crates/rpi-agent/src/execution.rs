//! Awaited execution barriers, independent of observational event delivery.
use crate::{AgentMessage, AgentToolResult, BoxFuture, ExecutionCommitError};
use rpi_ai::ToolCall;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Whether a result precedes or follows application result transformation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolResultStage {
    /// The tool implementation's result, before the after-tool hook.
    Raw,
    /// The final result, including synthetic results for skipped calls.
    Final,
}

/// Complete execution facts that must be accepted before execution advances.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ExecutionFact<'a> {
    /// A complete message, before insertion into core history and notification.
    Message(&'a AgentMessage),
    /// A validated, allowed call, immediately before invoking its implementation.
    ToolStarted(&'a ToolCall),
    /// A tool result, before the after-tool hook or final result notification.
    ToolResult {
        /// Invocation that produced this result.
        call: &'a ToolCall,
        /// Complete implementation or policy result.
        result: &'a AgentToolResult,
        /// Position relative to application result transformation.
        stage: ToolResultStage,
    },
}

/// A single execution owner accepting facts before dependent work starts.
///
/// Calls are serialized within a run and awaited even during cancellation.
/// The first failure stops further submissions and new work; already started
/// tools are still awaited. A failure can leave history unpaired: rebuild it
/// from the owner's accepted facts before continuing. Event observers retain
/// their separate failure semantics and cannot replace this interface.
pub trait ExecutionSink: Send + Sync + std::fmt::Debug {
    /// Accepts a fact or prevents execution from advancing past its barrier.
    ///
    /// # Errors
    /// Return a failure when the owner cannot accept the fact. The outcome may
    /// be uncertain; the core will not resubmit it or start dependent work.
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>>;
}

impl ExecutionSink for () {
    fn commit<'a>(
        &'a self,
        _fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Committer {
    sink: Arc<dyn ExecutionSink>,
    failure: Arc<Mutex<Option<ExecutionCommitError>>>,
}

impl Committer {
    pub fn new(sink: Arc<dyn ExecutionSink>) -> Self {
        Self {
            sink,
            failure: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn commit(&self, fact: ExecutionFact<'_>) -> Result<(), ExecutionCommitError> {
        let mut failure = self.failure.lock().await;
        if let Some(error) = failure.as_ref() {
            return Err(error.clone());
        }
        if let Err(error) = self.sink.commit(fact).await {
            *failure = Some(error.clone());
            return Err(error);
        }
        Ok(())
    }

    pub async fn failure(&self) -> Option<ExecutionCommitError> {
        self.failure.lock().await.clone()
    }
}
