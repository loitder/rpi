use crate::SessionEntry;
use rpi_ai::ToolCall;
use rpi_protocol::{EntryId, PromptInput, RunId, RunResult, SessionId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
pub(crate) const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub schema_version: u32,
    pub record_seq: u64,
    pub timestamp_ms: u128,
    #[serde(flatten)]
    pub body: Fact,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Fact {
    Header {
        session_id: SessionId,
        cwd: PathBuf,
    },
    RunAccepted {
        run_id: RunId,
        input: PromptInput,
    },
    RunStarted {
        run_id: RunId,
    },
    InputQueued {
        run_id: RunId,
        input: PromptInput,
        steering: bool,
    },
    Entry {
        entry: SessionEntry,
    },
    CursorMoved {
        cursor: Option<EntryId>,
    },
    ApprovalRequested {
        #[serde(serialize_with = "serialize_request")]
        request: rpi_protocol::ApprovalRequest,
    },
    PermissionDecided {
        run_id: RunId,
        entry_id: EntryId,
        call_id: String,
        request_id: Option<rpi_protocol::ApprovalId>,
        outcome: rpi_protocol::ApprovalOutcome,
        reason: String,
        origin: rpi_protocol::ToolOrigin,
        rule_id: Option<String>,
        scope: Option<rpi_protocol::ApprovalScope>,
    },
    ToolStarted {
        authorization_seq: u64,
        run_id: RunId,
        call: ToolCall,
    },
    ToolSettled {
        run_id: RunId,
        call_id: String,
        content: String,
        details: Option<serde_json::Value>,
        is_error: bool,
        final_result: bool,
    },
    RunSettled {
        result: RunResult,
    },
}

impl Record {
    pub fn decode(line: &[u8], sequence: u64) -> Result<Self, crate::SessionError> {
        let record: Self =
            serde_json::from_slice(line).map_err(|source| crate::SessionError::Corrupt {
                record_seq: sequence,
                reason: source.to_string(),
            })?;
        if record.schema_version != SCHEMA_VERSION || record.record_seq != sequence {
            return Err(crate::SessionError::Corrupt {
                record_seq: sequence,
                reason: "unsupported schema or noncontiguous sequence".into(),
            });
        }
        Ok(record)
    }
    pub fn encode(&self) -> Result<Vec<u8>, crate::SessionError> {
        let mut bytes = serde_json::to_vec(self)
            .map_err(|source| crate::SessionError::Invalid(source.to_string()))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

// Arguments already live in the committed assistant entry. Rebuild on replay.
fn serialize_request<S: serde::Serializer>(
    request: &rpi_protocol::ApprovalRequest,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut value = serde_json::to_value(request).map_err(serde::ser::Error::custom)?;
    value
        .as_object_mut()
        .expect("request is an object")
        .remove("arguments");
    value.serialize(serializer)
}
