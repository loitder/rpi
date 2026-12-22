//! A lazy, streaming-first SDK for explicitly configured model endpoints.
//!
//! Configure a [`Client`] using its builder, supply a complete [`Context`], then
//! consume [`AssistantStream::next`] or [`AssistantStream::finish`]. Complete calls
//! drive the same chain. Generation errors carry independent, non-replayable
//! partial messages; only successfully completed tool calls may be executed.
//!
//! ```no_run
//! use rpi_ai::*;
//! # async fn call() -> Result<(), Box<dyn std::error::Error>> {
//! let model = Model::new("local", "my-model", ApiKind::OpenAiChat);
//! let client = Client::builder()
//!     .provider(ProviderOptions::new("local", "http://localhost:8000/v1", Auth::None))
//!     .model(model.clone())
//!     .build()?;
//! let context = Context {
//!     messages: vec![Message::User(UserMessage {
//!         content: vec![UserContent::Text("hello".into())],
//!     })],
//!     ..Default::default()
//! };
//! let message = client.complete(
//!     &model, context, RequestOptions::default(), RequestControl::default(),
//! ).await?;
//! println!("{}", message.text());
//! # Ok(()) }
//! ```
pub mod api;
pub mod client;
pub mod context;
pub mod error;
pub mod message;
pub mod model;
pub mod provider;
pub mod request;
pub mod stream;
pub mod transform;
pub mod transport;
pub mod usage;
pub use client::{Client, ClientBuilder};
pub use context::{
    AnthropicContextEditing, CacheHints, Context, SystemBlock, Tool, canonicalize_json_value,
};
pub use error::{
    CompleteError, ConfigError, RequestError, StreamError, StreamErrorKind, classify_provider_error,
};
pub use message::{
    AssistantContent, AssistantMessage, Message, StopReason, ToolCall, ToolResultMessage,
    UserContent, UserMessage,
};
pub use model::{ApiKind, Model, ModelCapabilities, ModelKey};
pub use provider::{Auth, ProviderOptions, Secret};
pub use request::{ReasoningLevel, RequestControl, RequestOptions, ResourceLimits, ToolChoice};
pub use stream::{AssistantStream, BlockKind, ContentDelta, StreamEvent};
pub use tokio_util::sync::CancellationToken;
pub use transform::{ResolvedModel, TransformReport, TransformedMessages, transform_messages};
pub use usage::Usage;
