use crate::AgentMessage;
use rpi_ai::{Message, UserContent, UserMessage};

/// An owned batch of new messages, appended in order when execution begins.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentInput(pub(crate) Vec<AgentMessage>);

impl From<Vec<AgentMessage>> for AgentInput {
    fn from(messages: Vec<AgentMessage>) -> Self {
        Self(messages)
    }
}

impl From<AgentMessage> for AgentInput {
    fn from(message: AgentMessage) -> Self {
        Self(vec![message])
    }
}

impl From<Message> for AgentInput {
    fn from(message: Message) -> Self {
        AgentMessage::from(message).into()
    }
}

impl From<String> for AgentInput {
    fn from(text: String) -> Self {
        Message::User(UserMessage {
            content: vec![UserContent::Text(text)],
        })
        .into()
    }
}

impl From<&str> for AgentInput {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
