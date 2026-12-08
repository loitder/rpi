//! Best-effort display mapping; no persistence or execution policy.
use rpi_agent::{AgentEvent, AgentState, BoxFuture, EventSink, SubscriberError};
use rpi_ai::{ContentDelta, StreamEvent};
use rpi_protocol::{DisplayEvent, RunId};
use tokio::sync::broadcast;

#[derive(Debug)]
pub(crate) struct DisplayAdapter {
    pub events: broadcast::Sender<DisplayEvent>,
    pub run_id: RunId,
}

impl EventSink for DisplayAdapter {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        _: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            let run_id = self.run_id;
            let event = match event {
                AgentEvent::ModelRetry { retry, error } => DisplayEvent::ModelRetry {
                    run_id,
                    retry: *retry,
                    reason: error.to_string(),
                },
                AgentEvent::MessageUpdate(StreamEvent::BlockDelta {
                    delta: ContentDelta::Text(text),
                    ..
                }) => DisplayEvent::TextDelta {
                    run_id,
                    text: text.clone(),
                },
                AgentEvent::ToolExecutionStart(call) => DisplayEvent::ToolPreparing {
                    run_id,
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                },
                AgentEvent::ToolExecutionUpdate { call, update } => DisplayEvent::ToolProgress {
                    run_id,
                    call_id: call.id.clone(),
                    update: update.clone(),
                },
                _ => return Ok(()),
            };
            let _ = self.events.send(event);
            Ok(())
        })
    }
}
