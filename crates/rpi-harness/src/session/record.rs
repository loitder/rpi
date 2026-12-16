use crate::SessionEntry;
use rpi_ai::ToolCall;
use rpi_protocol::{
    ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalScope, Input, InputDelivery, ItemId, Run,
    RunId, Sequence, SessionId, SessionModelRef, StepSummary, Timestamp, ToolOrigin,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) const SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub schema_version: u32,
    pub record_seq: Sequence,
    pub timestamp: Timestamp,
    #[serde(flatten)]
    pub body: Fact,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Fact {
    Header {
        session_id: SessionId,
        cwd: PathBuf,
        model: SessionModelRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        metadata: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_session_id: Option<SessionId>,
        created_at: Timestamp,
    },
    SessionMetadataUpdated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        metadata: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived_at: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<SessionModelRef>,
        updated_at: Timestamp,
    },
    RunAccepted {
        run_id: RunId,
        input: Input,
        max_steps: usize,
        created_at: Timestamp,
    },
    RunStarted {
        run_id: RunId,
        started_at: Timestamp,
    },
    StepStarted {
        run_id: RunId,
        step_index: usize,
        model_id: String,
        started_at: Timestamp,
    },
    StepCompleted {
        summary: StepSummary,
    },
    InputQueued {
        run_id: RunId,
        input: Input,
        delivery: InputDelivery,
    },
    Entry {
        entry: SessionEntry,
    },
    BranchSelected {
        head_entry_id: Option<ItemId>,
    },
    ApprovalRequested {
        entry_id: ItemId,
        #[serde(serialize_with = "serialize_request")]
        request: ApprovalRequest,
    },
    PermissionDecided {
        run_id: RunId,
        entry_id: ItemId,
        item_id: ItemId,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<ApprovalId>,
        outcome: ApprovalOutcome,
        reason: String,
        origin: ToolOrigin,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<ApprovalScope>,
    },
    ToolStarted {
        authorization_seq: Sequence,
        run_id: RunId,
        call: ToolCall,
    },
    ToolSettled {
        run_id: RunId,
        call_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
        is_error: bool,
        final_result: bool,
    },
    RunSettled {
        run: Run,
    },
}

impl Record {
    pub fn decode(line: &[u8], sequence: u64) -> Result<Self, crate::SessionError> {
        let record: Self =
            serde_json::from_slice(line).map_err(|source| crate::SessionError::Corrupt {
                record_seq: sequence,
                reason: source.to_string(),
            })?;
        if record.schema_version != SCHEMA_VERSION || record.record_seq.value() != sequence {
            return Err(crate::SessionError::Corrupt {
                record_seq: sequence,
                reason: format!(
                    "unsupported schema version {} (expected {}) or noncontiguous sequence {}",
                    record.schema_version, SCHEMA_VERSION, record.record_seq
                ),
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
    request: &ApprovalRequest,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut value = serde_json::to_value(request).map_err(serde::ser::Error::custom)?;
    value
        .as_object_mut()
        .expect("request is an object")
        .remove("arguments");
    value.serialize(serializer)
}
