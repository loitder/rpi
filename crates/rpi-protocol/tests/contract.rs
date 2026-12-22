//! Wire contract and OpenAPI 3.1 schema tests for `rpi-protocol`.

use rpi_protocol::node::NodeKind;
use rpi_protocol::{
    ApiErrorBody, ApiErrorEnvelope, ApprovalDecision, ApprovalId, ApprovalKind, ApprovalReply,
    ApprovalRequest, ApprovalScope, ApprovalStatus, ApprovalStatusFilter, ArchivedFilter,
    ArtifactId, ArtifactLinesPage, BudgetSource, CheckoutRequest, CheckoutResponse,
    ClearInputsResponse, CloseSessionRequest, CloseSessionResponse, CompactSessionRequest,
    CompactSessionResponse, ContentPart, ContextBreakdown, ContextBreakdownSummary,
    ContextBudgetView, ContextNodeStatus, ContextNodeView, ContextToolGroupView, ContextToolsView,
    ContextTrigger, CorruptSessionRecord, CreateSessionRequest, EffectiveRule, EnqueueInputRequest,
    EnqueueInputResponse, EnvironmentSource, ErrorCode, ErrorType, ExpandSkillRequest,
    ExpandSkillResponse, ExportFormat, ExportedSession, ForkSessionRequest, GcOptions, GcReport,
    HealthResponse, IncompleteReason, Input, InputDelivery, Item, ItemDelta, ItemId, ItemStatus,
    ListMeta, ListPage, MessagePhase, ModelCapabilities, ModelInfo, ModelOptionsPatch, ModelRef,
    OpenSessionRequest, OpenSessionResponse, ParseIdError, ParseSequenceError, ParseTimestampError,
    PermissionEffect, PermissionMode, PermissionsConfig, PolicyRule, PolicyTier, PruneReason,
    PruneSessionRequest, PruneSessionResponse, PublicConfig, ReadyResponse, ReasoningEffort,
    RecoverySummary, RepairReport, RepairTarget, RepoPolicySummary, RequiredAction,
    ResolveSessionPrefixResponse, ResyncReason, RiskLevel, Run, RunId, RunStatus, SandboxMode,
    Sequence, ServerEvent, ServerEventPayload, ServerInfo, Session, SessionCloseReason,
    SessionContextView, SessionGrant, SessionId, SessionKind, SessionOrigin,
    SessionPermissionsView, SessionResources, SessionScopeFilter, SessionStatus, SessionStorage,
    SessionTreeNode, SessionTreeView, SkillRef, SortOrder, StartRunRequest, StepCacheStatsView,
    StepFinishReason, StepStatus, StepSummary, SystemBlockKind, SystemBlockView, ThinkingStatus,
    Timestamp, TitleSource, ToolDeclaration, ToolGroupKey, ToolOrigin, TruncatedTailRecord,
    UpdateSessionRequest, Usage, WorkspaceIdentity, WorkspaceTrust, WorkspaceTrustAction,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn ts() -> Timestamp {
    Timestamp::parse("2026-12-15T10:00:00.000Z").expect("valid timestamp")
}

fn ses_id() -> SessionId {
    SessionId::try_new("ses_01").expect("valid session id")
}

fn run_id() -> RunId {
    RunId::try_new("run_01").expect("valid run id")
}

fn item_id() -> ItemId {
    ItemId::try_new("itm_01").expect("valid item id")
}

fn apr_id() -> ApprovalId {
    ApprovalId::try_new("apr_01").expect("valid approval id")
}

fn sample_usage() -> Usage {
    Usage {
        input_tokens: Some(120),
        output_tokens: Some(45),
        cache_read_tokens: Some(30),
        cache_write_tokens: Some(10),
        reasoning_tokens: Some(15),
        total_tokens: Some(165),
    }
}

fn sample_approval() -> ApprovalRequest {
    let mut arguments = serde_json::Map::new();
    arguments.insert("command".into(), json!("cargo test"));
    ApprovalRequest {
        id: apr_id(),
        session_id: ses_id(),
        run_id: run_id(),
        step_index: 1,
        item_id: item_id(),
        call_id: "call_1".into(),
        kind: ApprovalKind::CommandExecution,
        tool_name: "bash".into(),
        origin: ToolOrigin::Builtin,
        arguments,
        cwd: "/workspace/rpi".into(),
        target_path: Some("/workspace/rpi/Cargo.toml".into()),
        reason: "shell command requires approval".into(),
        rule_id: Some("ask-bash".into()),
        session_scope: Some(ApprovalScope::Command {
            command: "cargo test".into(),
        }),
        allowed_decisions: vec![
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowSession,
            ApprovalDecision::Deny,
            ApprovalDecision::CancelRun,
        ],
        status: ApprovalStatus::Pending,
        created_at: ts(),
        expires_at: Some(Timestamp::parse("2026-12-15T10:05:00.000Z").expect("valid expiry")),
        risk_level: None,
        risk_badges: Vec::new(),
        agent_label: None,
    }
}

fn sample_session() -> Session {
    let mut metadata = BTreeMap::new();
    metadata.insert("client".into(), "cli".into());
    Session {
        id: ses_id(),
        title: Some("Refactor protocol".into()),
        title_source: Some(TitleSource::User),
        origin: SessionOrigin::Fork {
            source_session_id: SessionId::try_new("ses_parent").expect("valid parent id"),
            source_item_id: Some(item_id()),
        },
        cwd: "/workspace/rpi".into(),
        workspace: WorkspaceIdentity {
            project_id: "git:9a4f2c10e8b1".into(),
            repo_root: Some("/workspace/rpi".into()),
            git_branch: Some("main".into()),
        },
        loaded: true,
        storage: SessionStorage::Persisted,
        status: SessionStatus::RequiresAction,
        model: ModelRef {
            id: "claude-sonnet-4".into(),
            provider: Some("anthropic".into()),
        },
        active_run_id: Some(run_id()),
        record_seq: Sequence(12),
        event_seq: Some(Sequence(42)),
        run_count: 1,
        item_count: 3,
        active_subscribers: 2,
        usage: sample_usage(),
        last_message_preview: Some("Inspecting protocol types".into()),
        metadata,
        last_error: None,
        created_at: ts(),
        updated_at: ts(),
        archived_at: None,
    }
}

fn sample_run() -> Run {
    Run {
        id: run_id(),
        session_id: ses_id(),
        status: RunStatus::RequiresAction,
        max_steps: 32,
        step_count: 1,
        current_step_index: Some(1),
        required_action: Some(RequiredAction::Approvals {
            approvals: vec![sample_approval()],
        }),
        output_text: None,
        incomplete_reason: None,
        error: None,
        usage: sample_usage(),
        created_at: ts(),
        started_at: Some(ts()),
        completed_at: None,
    }
}

fn sample_step() -> StepSummary {
    StepSummary {
        step_index: 1,
        run_id: run_id(),
        session_id: ses_id(),
        status: StepStatus::Completed,
        model_id: "claude-sonnet-4".into(),
        usage: sample_usage(),
        finish_reason: Some(StepFinishReason::ToolCalls),
        item_ids: vec![item_id()],
        retry_count: 1,
        started_at: ts(),
        completed_at: Some(ts()),
        model_duration_ms: None,
        tool_duration_ms: None,
        context: None,
    }
}

#[test]
fn prefixed_ids_validate_prefix_and_charset_across_constructors_and_serde() {
    let session = SessionId::try_new("ses_Ab09_-z").expect("valid session id");
    assert_eq!(session.as_str(), "ses_Ab09_-z");
    assert_eq!(session.suffix(), "Ab09_-z");
    assert_eq!(SessionId::from_suffix("Ab09_-z").expect("valid"), session);

    let run = RunId::from_suffix("01").expect("valid run id");
    let item = ItemId::from_suffix("01").expect("valid item id");
    let approval = ApprovalId::from_suffix("01").expect("valid approval id");
    let artifact = ArtifactId::from_suffix("0001").expect("valid artifact id");

    assert_eq!(
        serde_json::to_value(&session).unwrap(),
        json!("ses_Ab09_-z")
    );
    assert_eq!(serde_json::to_value(&run).unwrap(), json!("run_01"));
    assert_eq!(serde_json::to_value(&item).unwrap(), json!("itm_01"));
    assert_eq!(serde_json::to_value(&approval).unwrap(), json!("apr_01"));
    assert_eq!(serde_json::to_value(&artifact).unwrap(), json!("art_0001"));

    // Empty and prefix-only rejections
    assert!(matches!(
        "".parse::<SessionId>(),
        Err(ParseIdError::InvalidPrefix { .. })
    ));
    assert!(matches!(
        "ses_".parse::<SessionId>(),
        Err(ParseIdError::EmptySuffix { .. })
    ));
    assert!(matches!(
        "run_".parse::<RunId>(),
        Err(ParseIdError::EmptySuffix { .. })
    ));
    assert!(matches!(
        "itm_".parse::<ItemId>(),
        Err(ParseIdError::EmptySuffix { .. })
    ));
    assert!(matches!(
        "apr_".parse::<ApprovalId>(),
        Err(ParseIdError::EmptySuffix { .. })
    ));

    // Invalid character rejections
    for bad in [
        "ses_a/b",
        "ses_a b",
        "ses_a.b",
        "ses_a:b",
        "ses_中文",
        "ses_../etc",
    ] {
        assert!(
            matches!(
                bad.parse::<SessionId>(),
                Err(ParseIdError::InvalidCharacters { .. })
            ),
            "expected invalid characters for {bad:?}"
        );
        assert!(
            serde_json::from_value::<SessionId>(json!(bad)).is_err(),
            "serde must reject {bad:?}"
        );
    }

    // Cross-prefix rejections via serde JSON
    assert!(serde_json::from_value::<SessionId>(json!("run_01")).is_err());
    assert!(serde_json::from_value::<RunId>(json!("ses_01")).is_err());
    assert!(serde_json::from_value::<ItemId>(json!("apr_01")).is_err());
    assert!(serde_json::from_value::<ApprovalId>(json!("itm_01")).is_err());
}

#[test]
fn sequence_serializes_strictly_as_decimal_string_including_u64_max() {
    for value in [0_u64, 1, 42, u64::MAX] {
        let seq = Sequence(value);
        let json_val = serde_json::to_value(seq).unwrap();
        assert_eq!(json_val, Value::String(value.to_string()));
        let back: Sequence = serde_json::from_value(json_val).unwrap();
        assert_eq!(back, seq);
        assert_eq!(back.value(), value);
    }

    assert_eq!(Sequence::ZERO.next(), Sequence(1));
    assert_eq!(Sequence(u64::MAX).checked_next(), None);

    // Reject JSON numbers and malformed strings
    assert!(serde_json::from_value::<Sequence>(json!(42)).is_err());
    assert!(serde_json::from_value::<Sequence>(json!("")).is_err());
    assert!(serde_json::from_value::<Sequence>(json!("-1")).is_err());
    assert!(serde_json::from_value::<Sequence>(json!("+1")).is_err());
    assert!(serde_json::from_value::<Sequence>(json!("12a")).is_err());
    assert!(serde_json::from_value::<Sequence>(json!("18446744073709551616")).is_err());

    assert_eq!("".parse::<Sequence>(), Err(ParseSequenceError::Empty));
    assert_eq!(
        "12x".parse::<Sequence>(),
        Err(ParseSequenceError::InvalidDigits)
    );
    assert_eq!(
        "18446744073709551616".parse::<Sequence>(),
        Err(ParseSequenceError::Overflow)
    );
}

#[test]
fn timestamp_formats_and_validates_iso8601_utc() {
    assert_eq!(
        Timestamp::from_unix_millis(0).as_str(),
        "1970-01-01T00:00:00.000Z"
    );
    // 2000-02-29T12:34:56.789Z (leap year divisible by 400)
    // Days from 1970-01-01 to 2000-02-29 = 11_016
    let leap_2000_ms = 11_016_u128 * 86_400_000 + (12 * 3600 + 34 * 60 + 56) * 1_000 + 789;
    assert_eq!(
        Timestamp::from_unix_millis(leap_2000_ms).as_str(),
        "2000-02-29T12:34:56.789Z"
    );
    // 2024-02-29T00:00:00.000Z (19_782 days since Unix epoch)
    assert_eq!(
        Timestamp::from_unix_millis(19_782_u128 * 86_400_000).as_str(),
        "2024-02-29T00:00:00.000Z"
    );

    let now = Timestamp::now_utc();
    assert_eq!(Timestamp::parse(now.as_str()).unwrap(), now);

    // Valid without fractional seconds and with sub-millisecond fractional digits
    let no_frac = Timestamp::parse("2026-12-15T10:00:00Z").expect("valid seconds precision");
    let round_trip: Timestamp =
        serde_json::from_value(serde_json::to_value(&no_frac).unwrap()).unwrap();
    assert_eq!(round_trip, no_frac);
    assert!(Timestamp::parse("2026-12-15T10:00:00.123456789Z").is_ok());

    // Invalid formats and out-of-range dates
    for bad_fmt in [
        "",
        "2026-12-15 10:00:00Z",
        "2026-12-15T10:00:00+00:00",
        "2026-12-15T10:00:00.Z",
        "2026-12-15T10:00:00.1234567890Z",
    ] {
        assert_eq!(
            Timestamp::parse(bad_fmt),
            Err(ParseTimestampError::InvalidFormat),
            "bad format {bad_fmt:?}"
        );
        assert!(serde_json::from_value::<Timestamp>(json!(bad_fmt)).is_err());
    }

    for out_of_range in [
        "2025-02-29T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-12-15T24:00:00Z",
        "2026-12-15T10:60:00Z",
        "2026-12-15T10:00:60Z",
    ] {
        assert_eq!(
            Timestamp::parse(out_of_range),
            Err(ParseTimestampError::OutOfRange),
            "out of range {out_of_range:?}"
        );
    }
}

#[test]
fn input_deserializes_string_and_parts_and_computes_helpers() {
    let from_str: Input = serde_json::from_value(json!("check workspace tests")).unwrap();
    assert_eq!(
        from_str.parts(),
        &[ContentPart::Text {
            text: "check workspace tests".into()
        }]
    );
    assert!(!from_str.is_blank());
    assert_eq!(from_str.plain_text(), "check workspace tests");

    let from_parts: Input = serde_json::from_value(json!([
        { "type": "text", "text": "inspect screenshot" },
        { "type": "image", "uri": "file:///tmp/shot.png", "mediaType": "image/png" },
        { "type": "file", "path": "Cargo.toml", "mediaType": "text/plain", "name": "Cargo.toml" },
        { "type": "custom", "kind": "diff_ref", "data": { "sha": "abc" } },
        { "type": "text", "text": "and summarize" }
    ]))
    .unwrap();
    assert_eq!(from_parts.parts().len(), 5);
    assert!(!from_parts.is_blank());
    assert_eq!(from_parts.plain_text(), "inspect screenshot\nand summarize");

    // Round-trip serialized Input (canonical array) and assert camelCase mediaType
    let serialized = serde_json::to_value(&from_parts).unwrap();
    assert_eq!(serialized[1]["type"], "image");
    assert_eq!(serialized[1]["mediaType"], "image/png");
    assert_eq!(serialized[2]["type"], "file");
    assert_eq!(serialized[2]["mediaType"], "text/plain");
    let back: Input = serde_json::from_value(serialized).unwrap();
    assert_eq!(back, from_parts);

    // Blankness checks
    assert!(Input::from("   \n\t ").is_blank());
    assert!(Input::new(vec![]).is_blank());
    assert!(
        !Input::new(vec![
            ContentPart::text("   "),
            ContentPart::Image {
                uri: Some("https://example.com/a.png".into()),
                data: None,
                media_type: "image/png".into(),
            }
        ])
        .is_blank()
    );
}

#[test]
fn usage_accumulates_and_serializes_in_camel_case() {
    let mut total = Usage::default();
    assert!(total.is_empty());
    assert_eq!(total.compute_total(), None);

    let step1 = Usage {
        input_tokens: Some(100),
        output_tokens: Some(25),
        cache_read_tokens: Some(40),
        cache_write_tokens: None,
        reasoning_tokens: Some(10),
        total_tokens: None,
    };
    assert_eq!(step1.compute_total(), Some(125));
    total.accumulate(&step1);

    let step2 = Usage {
        input_tokens: Some(50),
        output_tokens: Some(20),
        cache_read_tokens: None,
        cache_write_tokens: Some(5),
        reasoning_tokens: Some(7),
        total_tokens: Some(70),
    };
    total.accumulate(&step2);
    assert_eq!(
        total,
        Usage {
            input_tokens: Some(150),
            output_tokens: Some(45),
            cache_read_tokens: Some(40),
            cache_write_tokens: Some(5),
            reasoning_tokens: Some(17),
            total_tokens: Some(195),
        }
    );

    let json_val = serde_json::to_value(total).unwrap();
    assert_eq!(
        json_val,
        json!({
            "inputTokens": 150,
            "outputTokens": 45,
            "cacheReadTokens": 40,
            "cacheWriteTokens": 5,
            "reasoningTokens": 17,
            "totalTokens": 195
        })
    );
}

#[test]
fn core_models_round_trip_with_exact_camel_and_snake_case_keys() {
    // Session
    let session = sample_session();
    let session_json = serde_json::to_value(&session).unwrap();
    assert_eq!(session_json["id"], "ses_01");
    assert_eq!(session_json["status"], "requires_action");
    assert_eq!(session_json["titleSource"], "user");
    assert_eq!(session_json["storage"], "persisted");
    assert_eq!(session_json["origin"]["type"], "fork");
    assert_eq!(session_json["origin"]["sourceSessionId"], "ses_parent");
    assert_eq!(session_json["origin"]["sourceItemId"], "itm_01");
    assert_eq!(session_json["workspace"]["projectId"], "git:9a4f2c10e8b1");
    assert_eq!(session_json["runCount"], 1);
    assert_eq!(session_json["itemCount"], 3);
    assert_eq!(session_json["activeSubscribers"], 2);
    assert_eq!(session_json["activeRunId"], "run_01");
    assert_eq!(session_json["recordSeq"], "12");
    assert_eq!(session_json["eventSeq"], "42");
    assert_eq!(session_json["createdAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(session_json["updatedAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(
        serde_json::from_value::<Session>(session_json).unwrap(),
        session
    );
    assert_eq!(session.origin.kind(), SessionKind::Primary);
    assert_eq!(
        SessionOrigin::Subagent {
            parent_session_id: ses_id(),
            parent_run_id: run_id(),
            parent_call_id: "call_1".into(),
            role: Some("research".into()),
        }
        .kind(),
        SessionKind::Subagent
    );

    // Run
    let mut run = sample_run();
    run.status = RunStatus::Incomplete;
    run.incomplete_reason = Some(IncompleteReason::MaxSteps);
    run.output_text = Some("partial answer".into());
    run.completed_at = Some(ts());
    assert!(run.status.is_terminal());
    assert!(!RunStatus::InProgress.is_terminal());

    let run_json = serde_json::to_value(&run).unwrap();
    assert_eq!(run_json["sessionId"], "ses_01");
    assert_eq!(run_json["status"], "incomplete");
    assert_eq!(run_json["maxSteps"], 32);
    assert_eq!(run_json["stepCount"], 1);
    assert_eq!(run_json["currentStepIndex"], 1);
    assert_eq!(run_json["requiredAction"]["type"], "approvals");
    assert_eq!(run_json["outputText"], "partial answer");
    assert_eq!(run_json["incompleteReason"], "max_steps");
    assert_eq!(run_json["createdAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(run_json["startedAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(run_json["completedAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(serde_json::from_value::<Run>(run_json).unwrap(), run);

    // StepSummary
    let step = sample_step();
    let step_json = serde_json::to_value(&step).unwrap();
    assert_eq!(step_json["stepIndex"], 1);
    assert_eq!(step_json["runId"], "run_01");
    assert_eq!(step_json["sessionId"], "ses_01");
    assert_eq!(step_json["status"], "completed");
    assert_eq!(step_json["modelId"], "claude-sonnet-4");
    assert_eq!(step_json["finishReason"], "tool_calls");
    assert_eq!(step_json["itemIds"], json!(["itm_01"]));
    assert_eq!(step_json["retryCount"], 1);
    assert_eq!(step_json["startedAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(step_json["completedAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(
        serde_json::from_value::<StepSummary>(step_json).unwrap(),
        step
    );

    // ApprovalRequest & ApprovalReply
    let approval = sample_approval();
    let apr_json = serde_json::to_value(&approval).unwrap();
    assert_eq!(apr_json["sessionId"], "ses_01");
    assert_eq!(apr_json["runId"], "run_01");
    assert_eq!(apr_json["stepIndex"], 1);
    assert_eq!(apr_json["itemId"], "itm_01");
    assert_eq!(apr_json["callId"], "call_1");
    assert_eq!(apr_json["kind"], "command_execution");
    assert_eq!(apr_json["toolName"], "bash");
    assert_eq!(apr_json["origin"], json!({ "kind": "builtin" }));
    assert_eq!(apr_json["targetPath"], "/workspace/rpi/Cargo.toml");
    assert_eq!(apr_json["ruleId"], "ask-bash");
    assert_eq!(
        apr_json["sessionScope"],
        json!({ "kind": "command", "command": "cargo test" })
    );
    assert_eq!(
        apr_json["allowedDecisions"],
        json!(["allow_once", "allow_session", "deny", "cancel_run"])
    );
    assert_eq!(apr_json["status"], "pending");
    assert_eq!(apr_json["createdAt"], "2026-12-15T10:00:00.000Z");
    assert_eq!(apr_json["expiresAt"], "2026-12-15T10:05:00.000Z");
    assert_eq!(
        serde_json::from_value::<ApprovalRequest>(apr_json).unwrap(),
        approval
    );

    let reply = ApprovalReply {
        decision: ApprovalDecision::AllowOnce,
        reason: Some("looks safe".into()),
    };
    let reply_json = serde_json::to_value(&reply).unwrap();
    assert_eq!(
        reply_json,
        json!({ "decision": "allow_once", "reason": "looks safe" })
    );
    assert_eq!(
        serde_json::from_value::<ApprovalReply>(reply_json).unwrap(),
        reply
    );
}

#[test]
fn all_six_item_variants_and_four_deltas_match_wire_contract() {
    let mut tool_args = serde_json::Map::new();
    tool_args.insert("path".into(), json!("README.md"));
    let mut tool_meta = serde_json::Map::new();
    tool_meta.insert("exitCode".into(), json!(0));

    let items = vec![
        Item::UserMessage {
            id: ItemId::from_suffix("1").unwrap(),
            session_id: ses_id(),
            run_id: Some(run_id()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            delivery: InputDelivery::FollowUp,
            content: vec![ContentPart::text("hello")],
            created_at: ts(),
        },
        Item::AssistantMessage {
            id: ItemId::from_suffix("2").unwrap(),
            session_id: ses_id(),
            run_id: Some(run_id()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            phase: MessagePhase::Final,
            content: vec![ContentPart::text("done")],
            created_at: ts(),
        },
        Item::Reasoning {
            id: ItemId::from_suffix("3").unwrap(),
            session_id: ses_id(),
            run_id: Some(run_id()),
            step_index: Some(1),
            status: ItemStatus::Completed,
            summary: Some("checked files".into()),
            text: Some("step by step".into()),
            redacted: Some(false),
            created_at: ts(),
        },
        Item::ToolCall {
            id: ItemId::from_suffix("4").unwrap(),
            session_id: ses_id(),
            run_id: Some(run_id()),
            step_index: Some(1),
            status: ItemStatus::AwaitingApproval,
            call_id: "call_42".into(),
            tool_name: "read".into(),
            origin: ToolOrigin::Mcp {
                server: "docs".into(),
                tool: "search".into(),
                connection: "conn_1".into(),
            },
            arguments: tool_args,
            output: Some(vec![ContentPart::text("ok")]),
            artifact_id: Some(ArtifactId::from_suffix("0002").unwrap()),
            metadata: Some(tool_meta),
            is_error: Some(false),
            approval_id: Some(apr_id()),
            approval_outcome: Some(ApprovalStatus::Allowed),
            created_at: ts(),
        },
        Item::Compaction {
            id: ItemId::from_suffix("5").unwrap(),
            session_id: ses_id(),
            status: ItemStatus::Completed,
            summary: "condensed earlier turns".into(),
            retained_from_item_id: ItemId::from_suffix("4").unwrap(),
            created_at: ts(),
        },
        Item::Custom {
            id: ItemId::from_suffix("6").unwrap(),
            session_id: ses_id(),
            run_id: Some(run_id()),
            step_index: Some(2),
            status: ItemStatus::Completed,
            kind: "checkpoint".into(),
            data: json!({ "tag": "v1" }),
            created_at: ts(),
        },
    ];

    let expected_types = [
        "user_message",
        "assistant_message",
        "reasoning",
        "tool_call",
        "compaction",
        "custom",
    ];

    for (item, expected_type) in items.iter().zip(expected_types) {
        assert_eq!(item.session_id(), &ses_id());
        let val = serde_json::to_value(item).unwrap();
        assert_eq!(val["type"], expected_type);
        assert!(val.get("sessionId").is_some(), "missing sessionId in {val}");
        assert!(val.get("createdAt").is_some(), "missing createdAt in {val}");
        assert!(
            val.get("session_id").is_none(),
            "unexpected snake_case session_id in {val}"
        );
        let back: Item = serde_json::from_value(val).unwrap();
        assert_eq!(&back, item);
    }

    // Specific field checks on tool_call and compaction
    let tool_json = serde_json::to_value(&items[3]).unwrap();
    assert_eq!(tool_json["runId"], "run_01");
    assert_eq!(tool_json["stepIndex"], 1);
    assert_eq!(tool_json["callId"], "call_42");
    assert_eq!(tool_json["toolName"], "read");
    assert_eq!(tool_json["isError"], false);
    assert_eq!(tool_json["approvalId"], "apr_01");
    assert_eq!(tool_json["approvalOutcome"], "allowed");
    assert_eq!(tool_json["status"], "awaiting_approval");

    let compaction_json = serde_json::to_value(&items[4]).unwrap();
    assert_eq!(compaction_json["retainedFromItemId"], "itm_4");
    assert_eq!(items[4].run_id(), None);
    assert_eq!(items[4].step_index(), None);

    // ListPage<Item>
    let page = ListPage {
        data: items,
        has_more: true,
        next_cursor: Some("cur_02".into()),
        meta: Some(ListMeta {
            record_seq: Some(Sequence(99)),
        }),
    };
    let page_json = serde_json::to_value(&page).unwrap();
    assert_eq!(page_json["hasMore"], true);
    assert_eq!(page_json["nextCursor"], "cur_02");
    assert_eq!(page_json["meta"]["recordSeq"], "99");
    assert_eq!(
        serde_json::from_value::<ListPage<Item>>(page_json).unwrap(),
        page
    );

    // All 4 ItemDelta variants
    let deltas = [
        (
            ItemDelta::TextDelta { text: "hi".into() },
            json!({ "type": "text_delta", "text": "hi" }),
        ),
        (
            ItemDelta::ReasoningDelta { text: "hmm".into() },
            json!({ "type": "reasoning_delta", "text": "hmm" }),
        ),
        (
            ItemDelta::ToolArgumentsDelta {
                text: "{\"a\":1}".into(),
            },
            json!({ "type": "tool_arguments_delta", "text": "{\"a\":1}" }),
        ),
        (
            ItemDelta::ToolOutputDelta {
                update: json!({ "stdout": "line 1" }),
            },
            json!({ "type": "tool_output_delta", "update": { "stdout": "line 1" } }),
        ),
    ];
    for (delta, expected) in deltas {
        let val = serde_json::to_value(&delta).unwrap();
        assert_eq!(val, expected);
        assert_eq!(serde_json::from_value::<ItemDelta>(val).unwrap(), delta);
    }
}

#[test]
fn all_seventeen_server_events_flatten_envelope_and_match_sse_names() {
    let sample_item = Item::AssistantMessage {
        id: item_id(),
        session_id: ses_id(),
        run_id: Some(run_id()),
        step_index: Some(1),
        status: ItemStatus::InProgress,
        phase: MessagePhase::Commentary,
        content: vec![ContentPart::text("working")],
        created_at: ts(),
    };

    let payloads: Vec<(&str, ServerEventPayload)> = vec![
        (
            "stream.connected",
            ServerEventPayload::StreamConnected {
                session: Box::new(sample_session()),
                pending_approvals: vec![sample_approval()],
            },
        ),
        (
            "stream.resync_required",
            ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::CursorExpired,
                current_event_seq: Sequence(50),
                current_record_seq: Sequence(20),
            },
        ),
        (
            "session.updated",
            ServerEventPayload::SessionUpdated {
                session: Box::new(sample_session()),
            },
        ),
        (
            "session.closed",
            ServerEventPayload::SessionClosed {
                reason: SessionCloseReason::IdleTimeout,
            },
        ),
        (
            "run.created",
            ServerEventPayload::RunCreated {
                run: Box::new(sample_run()),
            },
        ),
        (
            "run.started",
            ServerEventPayload::RunStarted {
                run: Box::new(sample_run()),
            },
        ),
        (
            "run.requires_action",
            ServerEventPayload::RunRequiresAction {
                run: Box::new(sample_run()),
            },
        ),
        (
            "run.completed",
            ServerEventPayload::RunCompleted {
                run: Box::new(sample_run()),
            },
        ),
        (
            "step.started",
            ServerEventPayload::StepStarted {
                run_id: run_id(),
                step_index: 1,
                model_id: "claude-sonnet-4".into(),
            },
        ),
        (
            "step.retrying",
            ServerEventPayload::StepRetrying {
                run_id: run_id(),
                step_index: 1,
                attempt: 2,
                error: ApiErrorBody::new(ErrorCode::ServerOverloaded, "upstream 429"),
            },
        ),
        (
            "step.completed",
            ServerEventPayload::StepCompleted {
                step: Box::new(sample_step()),
            },
        ),
        (
            "item.started",
            ServerEventPayload::ItemStarted {
                run_id: run_id(),
                step_index: 1,
                item: Box::new(sample_item.clone()),
            },
        ),
        (
            "item.delta",
            ServerEventPayload::ItemDelta {
                run_id: run_id(),
                step_index: 1,
                item_id: item_id(),
                delta: ItemDelta::ReasoningDelta {
                    text: "analyzing".into(),
                },
            },
        ),
        (
            "item.completed",
            ServerEventPayload::ItemCompleted {
                run_id: run_id(),
                step_index: 1,
                item: Box::new(sample_item),
            },
        ),
        (
            "approval.requested",
            ServerEventPayload::ApprovalRequested {
                approval: Box::new(sample_approval()),
            },
        ),
        (
            "approval.resolved",
            ServerEventPayload::ApprovalResolved {
                approval: Box::new(sample_approval()),
            },
        ),
        (
            "context.pruned",
            ServerEventPayload::ContextPruned {
                anchor_item_id: item_id(),
                trigger: ContextTrigger::Auto,
                pruned_count: 3,
                saved_tokens: 21_718,
            },
        ),
    ];

    assert_eq!(payloads.len(), 17);

    for (idx, (expected_name, payload)) in payloads.into_iter().enumerate() {
        let event = ServerEvent::new(
            format!("evt_{idx}"),
            ts(),
            ses_id(),
            Sequence(idx as u64 + 1),
            Sequence(10),
            payload,
        );
        assert_eq!(event.event_type(), expected_name);

        let val = serde_json::to_value(&event).unwrap();
        assert_eq!(val["type"], expected_name);
        assert_eq!(val["eventId"], format!("evt_{idx}"));
        assert_eq!(val["timestamp"], "2026-12-15T10:00:00.000Z");
        assert_eq!(val["sessionId"], "ses_01");
        assert_eq!(val["eventSeq"], (idx as u64 + 1).to_string());
        assert_eq!(val["recordSeq"], "10");
        assert!(
            val.get("payload").is_none(),
            "ServerEvent must flatten payload at top level: {val}"
        );

        if expected_name == "context.pruned" {
            assert_eq!(val["anchorItemId"], "itm_01");
            assert_eq!(val["trigger"], "auto");
            assert_eq!(val["prunedCount"], 3);
            assert_eq!(val["savedTokens"], 21_718);
        }

        let back: ServerEvent = serde_json::from_value(val).unwrap();
        assert_eq!(back, event);
    }
}

#[test]
fn error_codes_cover_all_design_codes_and_envelope_round_trips() {
    let cases = [
        (
            ErrorCode::MalformedJson,
            "malformed_json",
            ErrorType::InvalidRequestError,
            400,
            false,
        ),
        (
            ErrorCode::InvalidParameter,
            "invalid_parameter",
            ErrorType::InvalidRequestError,
            400,
            false,
        ),
        (
            ErrorCode::BlankInput,
            "blank_input",
            ErrorType::InvalidRequestError,
            400,
            false,
        ),
        (
            ErrorCode::Unauthenticated,
            "unauthenticated",
            ErrorType::AuthenticationError,
            401,
            false,
        ),
        (
            ErrorCode::InvalidToken,
            "invalid_token",
            ErrorType::AuthenticationError,
            401,
            false,
        ),
        (
            ErrorCode::Forbidden,
            "forbidden",
            ErrorType::PermissionError,
            403,
            false,
        ),
        (
            ErrorCode::WorkspaceNotAllowed,
            "workspace_not_allowed",
            ErrorType::PermissionError,
            403,
            false,
        ),
        (
            ErrorCode::PolicyCeilingExceeded,
            "policy_ceiling_exceeded",
            ErrorType::PermissionError,
            403,
            false,
        ),
        (
            ErrorCode::SessionNotFound,
            "session_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::RunNotFound,
            "run_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::ItemNotFound,
            "item_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::ApprovalNotFound,
            "approval_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::ModelNotFound,
            "model_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::SkillNotFound,
            "skill_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::ArtifactNotFound,
            "artifact_not_found",
            ErrorType::NotFoundError,
            404,
            false,
        ),
        (
            ErrorCode::WaitTimeout,
            "wait_timeout",
            ErrorType::TimeoutError,
            408,
            true,
        ),
        (
            ErrorCode::SessionBusy,
            "session_busy",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::SessionAlreadyExists,
            "session_already_exists",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::StaleRun,
            "stale_run",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::ApprovalConflict,
            "approval_conflict",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::IdempotencyConflict,
            "idempotency_conflict",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::AmbiguousPrefix,
            "ambiguous_prefix",
            ErrorType::ConflictError,
            409,
            false,
        ),
        (
            ErrorCode::UnsupportedMediaType,
            "unsupported_media_type",
            ErrorType::InvalidRequestError,
            415,
            false,
        ),
        (
            ErrorCode::InvalidApprovalDecision,
            "invalid_approval_decision",
            ErrorType::InvalidRequestError,
            422,
            false,
        ),
        (
            ErrorCode::InvalidCursor,
            "invalid_cursor",
            ErrorType::InvalidRequestError,
            422,
            false,
        ),
        (
            ErrorCode::InvalidCompactionBoundary,
            "invalid_compaction_boundary",
            ErrorType::InvalidRequestError,
            422,
            false,
        ),
        (
            ErrorCode::ContextOverflow,
            "context_overflow",
            ErrorType::InvalidRequestError,
            422,
            false,
        ),
        (
            ErrorCode::NonTextArtifact,
            "non_text_artifact",
            ErrorType::InvalidRequestError,
            422,
            false,
        ),
        (
            ErrorCode::SessionLocked,
            "session_locked",
            ErrorType::ConflictError,
            423,
            false,
        ),
        (
            ErrorCode::ServerOverloaded,
            "server_overloaded",
            ErrorType::RateLimitError,
            429,
            true,
        ),
        (
            ErrorCode::SessionFaulted,
            "session_faulted",
            ErrorType::ServerError,
            500,
            false,
        ),
        (
            ErrorCode::SessionCorrupt,
            "session_corrupt",
            ErrorType::ServerError,
            500,
            false,
        ),
        (
            ErrorCode::InternalError,
            "internal_error",
            ErrorType::ServerError,
            500,
            false,
        ),
        (
            ErrorCode::ServerShuttingDown,
            "server_shutting_down",
            ErrorType::ServerError,
            503,
            true,
        ),
    ];

    assert_eq!(cases.len(), 34);
    for (code, wire, err_type, _status, retryable) in cases {
        assert_eq!(code.as_str(), wire);
        assert_eq!(wire.parse::<ErrorCode>().unwrap(), code);
        assert_eq!(code.error_type(), err_type);
        assert_eq!(code.default_retryable(), retryable);
        assert_eq!(
            serde_json::to_value(code).unwrap(),
            Value::String(wire.into())
        );
    }

    let mut details = serde_json::Map::new();
    details.insert("activeRunId".into(), json!("run_01"));
    let mut body = ApiErrorBody::new(ErrorCode::SessionBusy, "session already has an active run")
        .with_param("sessionId")
        .with_details(details);
    body.request_id = Some("req_123".into());
    let envelope = body.into_envelope();
    assert_eq!(envelope.error.known_code(), Some(ErrorCode::SessionBusy));

    let env_json = serde_json::to_value(&envelope).unwrap();
    assert_eq!(
        env_json,
        json!({
            "error": {
                "type": "conflict_error",
                "code": "session_busy",
                "message": "session already has an active run",
                "param": "sessionId",
                "retryable": false,
                "requestId": "req_123",
                "details": { "activeRunId": "run_01" }
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<ApiErrorEnvelope>(env_json).unwrap(),
        envelope
    );

    // Forward-compatible unknown code string
    let custom: ApiErrorEnvelope = serde_json::from_value(json!({
        "error": {
            "type": "server_error",
            "code": "future_server_code",
            "message": "new error",
            "retryable": true
        }
    }))
    .unwrap();
    assert_eq!(custom.error.code, "future_server_code");
    assert_eq!(custom.error.known_code(), None);
}

#[test]
fn api_dtos_tree_and_resources_round_trip_in_camel_case() {
    let create = CreateSessionRequest {
        title: Some("Demo".into()),
        cwd: Some("/workspace/rpi".into()),
        model_id: Some("claude-sonnet-4".into()),
        persistence: Some(SessionStorage::Persisted),
        origin: None,
        options: Some(ModelOptionsPatch {
            temperature: Some(0.25),
            max_tokens: Some(4096),
            reasoning: Some(ReasoningEffort::High),
        }),
        permissions: Some(PermissionsConfig {
            mode: PermissionMode::Auto,
            rules: vec![PolicyRule {
                tool: vec!["file_read".into()],
                external_directory: Some(false),
                ..PolicyRule::new("allow-read", PermissionEffect::Allow)
            }],
        }),
        approval_timeout_ms: Some(30_000),
        builtin_tools: Some(vec!["read".into(), "edit".into()]),
        max_steps: Some(16),
        metadata: Some(BTreeMap::from([("env".into(), "test".into())])),
    };
    let create_json = serde_json::to_value(&create).unwrap();
    assert_eq!(create_json["modelId"], "claude-sonnet-4");
    assert_eq!(create_json["approvalTimeoutMs"], 30_000);
    assert_eq!(create_json["builtinTools"], json!(["read", "edit"]));
    assert_eq!(create_json["maxSteps"], 16);
    assert!(create_json.get("contextBudget").is_none());
    assert!(create_json.get("autoCompact").is_none());
    assert_eq!(create_json["options"]["maxTokens"], 4096);
    assert_eq!(create_json["options"]["reasoning"], "high");
    assert_eq!(
        serde_json::from_value::<CreateSessionRequest>(create_json).unwrap(),
        create
    );

    // StartRunRequest accepts bare string input
    let start_from_str: StartRunRequest = serde_json::from_value(json!({
        "input": "run tests",
        "maxSteps": 8
    }))
    .unwrap();
    assert_eq!(start_from_str.input.plain_text(), "run tests");
    assert_eq!(start_from_str.max_steps, Some(8));

    // CheckoutResponse explicitly preserves null headItemId
    let checkout_empty = CheckoutResponse {
        head_item_id: None,
        record_seq: Sequence(5),
    };
    let checkout_json = serde_json::to_value(&checkout_empty).unwrap();
    assert_eq!(
        checkout_json,
        json!({ "headItemId": null, "recordSeq": "5" })
    );
    assert_eq!(
        serde_json::from_value::<CheckoutResponse>(checkout_json).unwrap(),
        checkout_empty
    );

    // Remaining API DTOs round-trip checks
    let health = HealthResponse {
        status: "ok".into(),
    };
    let ready = ReadyResponse {
        ready: true,
        status: "ready".into(),
    };
    let info = ServerInfo {
        name: "rpi-server".into(),
        version: "0.1.0".into(),
        protocol_version: "v1".into(),
        features: vec!["sse".into(), "openapi".into()],
        loaded_sessions: 2,
    };
    let config = PublicConfig {
        default_cwd: "/workspace/rpi".into(),
        allowed_roots: vec!["/workspace".into()],
        default_model_id: Some("claude-sonnet-4".into()),
        permissions_ceiling: PermissionsConfig::default(),
        allow_full_access: false,
        builtin_tools: vec!["read".into(), "bash".into()],
        default_max_steps: 32,
        default_approval_timeout_ms: Some(60_000),
        idle_unload_seconds: Some(600),
        config_files: vec!["~/.rpi/config.toml".into()],
    };
    let model = ModelInfo {
        id: "claude-sonnet-4".into(),
        provider: "anthropic".into(),
        api: "anthropic-messages".into(),
        is_default: true,
        context_window: Some(200_000),
        max_output_tokens: Some(8_192),
        capabilities: ModelCapabilities {
            image_input: true,
            reasoning: true,
            tool_calling: true,
        },
    };
    let open_resp = OpenSessionResponse {
        session: sample_session(),
        recovered: Some(RecoverySummary {
            truncated_tail_bytes: 12,
            interrupted_runs: 1,
            expired_approvals: 1,
        }),
    };
    let close_resp = CloseSessionResponse {
        id: ses_id(),
        closed: true,
    };
    let enqueue_req = EnqueueInputRequest {
        delivery: InputDelivery::Steer,
        input: Input::from("focus on tests"),
    };
    let enqueue_resp = EnqueueInputResponse {
        accepted: true,
        record_seq: Sequence(13),
    };
    let clear_resp = ClearInputsResponse { cleared: true };
    let tree = SessionTreeView {
        session_id: ses_id(),
        head_id: Some(item_id()),
        record_seq: Sequence(12),
        nodes: vec![SessionTreeNode {
            id: item_id(),
            parent_id: None,
            kind: NodeKind::User,
            run_id: Some(run_id()),
            step_index: Some(1),
            on_active_path: true,
            checkoutable: true,
            created_at: ts(),
            preview: Some("hello".into()),
        }],
    };
    let resources = SessionResources {
        instructions: vec!["/workspace/rpi/AGENTS.md".into()],
        skills: vec![SkillRef {
            name: "rpi-rust-style".into(),
            path: "/workspace/rpi/.agents/skills/rpi-rust-style/SKILL.md".into(),
            description: Some("Rust style rules".into()),
        }],
        tools: vec![ToolDeclaration {
            name: "read".into(),
            origin: ToolOrigin::Builtin,
            description: "Read a file".into(),
            parameters: Some(json!({ "type": "object" })),
        }],
    };
    let resources_json = serde_json::to_value(&resources).unwrap();
    assert!(
        resources_json.get("promptTemplates").is_none(),
        "SessionResources must not serialize promptTemplates"
    );

    assert_eq!(
        serde_json::from_value::<HealthResponse>(serde_json::to_value(&health).unwrap()).unwrap(),
        health
    );
    assert_eq!(
        serde_json::from_value::<ReadyResponse>(serde_json::to_value(&ready).unwrap()).unwrap(),
        ready
    );
    assert_eq!(
        serde_json::from_value::<ServerInfo>(serde_json::to_value(&info).unwrap()).unwrap(),
        info
    );
    assert_eq!(
        serde_json::from_value::<PublicConfig>(serde_json::to_value(&config).unwrap()).unwrap(),
        config
    );
    assert_eq!(
        serde_json::from_value::<ModelInfo>(serde_json::to_value(&model).unwrap()).unwrap(),
        model
    );
    assert_eq!(
        serde_json::from_value::<OpenSessionResponse>(serde_json::to_value(&open_resp).unwrap())
            .unwrap(),
        open_resp
    );
    assert_eq!(
        serde_json::from_value::<CloseSessionResponse>(serde_json::to_value(&close_resp).unwrap())
            .unwrap(),
        close_resp
    );
    assert_eq!(
        serde_json::from_value::<EnqueueInputRequest>(serde_json::to_value(&enqueue_req).unwrap())
            .unwrap(),
        enqueue_req
    );
    assert_eq!(
        serde_json::from_value::<EnqueueInputResponse>(
            serde_json::to_value(&enqueue_resp).unwrap()
        )
        .unwrap(),
        enqueue_resp
    );
    assert_eq!(
        serde_json::from_value::<ClearInputsResponse>(serde_json::to_value(&clear_resp).unwrap())
            .unwrap(),
        clear_resp
    );
    assert_eq!(
        serde_json::from_value::<SessionTreeView>(serde_json::to_value(&tree).unwrap()).unwrap(),
        tree
    );
    assert_eq!(
        serde_json::from_value::<SessionResources>(serde_json::to_value(&resources).unwrap())
            .unwrap(),
        resources
    );

    // Filter and request defaults
    assert_eq!(
        serde_json::to_value(SessionScopeFilter::Persisted).unwrap(),
        json!("persisted")
    );
    assert_eq!(
        serde_json::to_value(ArchivedFilter::False).unwrap(),
        json!("false")
    );
    assert_eq!(
        serde_json::to_value(ApprovalStatusFilter::Pending).unwrap(),
        json!("pending")
    );
    assert_eq!(
        serde_json::to_value(SortOrder::Desc).unwrap(),
        json!("desc")
    );
    assert_eq!(
        serde_json::from_value::<UpdateSessionRequest>(json!({})).unwrap(),
        UpdateSessionRequest::default()
    );
    let update_with_model = UpdateSessionRequest {
        title: Some("Switched".into()),
        metadata: None,
        archived: None,
        model_id: Some("local-qwen".into()),
        options: Some(ModelOptionsPatch {
            temperature: Some(0.1),
            max_tokens: None,
            reasoning: None,
        }),
    };
    let update_json = serde_json::to_value(&update_with_model).unwrap();
    assert_eq!(update_json["modelId"], "local-qwen");
    assert_eq!(
        serde_json::from_value::<UpdateSessionRequest>(update_json).unwrap(),
        update_with_model
    );

    let expand_req = ExpandSkillRequest {
        arguments: Some("src/main.rs".into()),
    };
    let expand_req_json = serde_json::to_value(&expand_req).unwrap();
    assert_eq!(expand_req_json, json!({ "arguments": "src/main.rs" }));
    assert_eq!(
        serde_json::from_value::<ExpandSkillRequest>(expand_req_json).unwrap(),
        expand_req
    );
    assert_eq!(
        serde_json::from_value::<ExpandSkillRequest>(json!({})).unwrap(),
        ExpandSkillRequest::default()
    );

    let expand_resp = ExpandSkillResponse {
        name: "review".into(),
        path: "/workspace/.agents/skills/review/SKILL.md".into(),
        expanded_text: "Use skill review...".into(),
    };
    let expand_resp_json = serde_json::to_value(&expand_resp).unwrap();
    assert_eq!(expand_resp_json["expandedText"], "Use skill review...");
    assert_eq!(
        serde_json::from_value::<ExpandSkillResponse>(expand_resp_json).unwrap(),
        expand_resp
    );
    assert_eq!(
        serde_json::from_value::<OpenSessionRequest>(json!({})).unwrap(),
        OpenSessionRequest::default()
    );
    assert_eq!(
        serde_json::from_value::<CloseSessionRequest>(json!({})).unwrap(),
        CloseSessionRequest::default()
    );
    assert_eq!(
        serde_json::from_value::<ForkSessionRequest>(json!({})).unwrap(),
        ForkSessionRequest::default()
    );
    assert_eq!(
        serde_json::from_value::<CompactSessionRequest>(json!({})).unwrap(),
        CompactSessionRequest::default()
    );
    assert_eq!(
        serde_json::from_value::<CheckoutRequest>(json!({})).unwrap(),
        CheckoutRequest::default()
    );

    let compact_resp = CompactSessionResponse {
        compaction_item: Item::Compaction {
            id: item_id(),
            session_id: ses_id(),
            status: ItemStatus::Completed,
            summary: "summary".into(),
            retained_from_item_id: item_id(),
            created_at: ts(),
        },
        record_seq: Sequence(14),
    };
    assert_eq!(
        serde_json::from_value::<CompactSessionResponse>(
            serde_json::to_value(&compact_resp).unwrap()
        )
        .unwrap(),
        compact_resp
    );
}

#[test]
fn session_context_view_known_and_unknown_windows_breakdown_and_prune_dtos_match_wire_contract() {
    // Verify deterministic ToolGroupKey ordering
    let builtin = ToolGroupKey::from(&ToolOrigin::Builtin);
    let extension = ToolGroupKey::from(&ToolOrigin::Extension {
        name: "lint".into(),
    });
    let mcp = ToolGroupKey::from(&ToolOrigin::Mcp {
        server: "github".into(),
        tool: "get_issue".into(),
        connection: "c1".into(),
    });
    let dynamic = ToolGroupKey::from(&ToolOrigin::Dynamic);
    assert_eq!(builtin, ToolGroupKey::Builtin);
    assert_eq!(
        extension,
        ToolGroupKey::Extension {
            extension: "lint".into()
        }
    );
    assert_eq!(
        mcp,
        ToolGroupKey::Mcp {
            server: "github".into()
        }
    );
    assert_eq!(dynamic, ToolGroupKey::Dynamic);
    assert!(builtin < extension && extension < mcp && mcp < dynamic);

    // Known 200k window matching 01-context-design.md Example 5 wire JSON
    let breakdown = ContextBreakdown {
        system_base: 420,
        instructions: 1430,
        skills_catalog: 380,
        tools_builtin: 2100,
        tools_extension: 0,
        tools_mcp: 1850,
        compaction_summary: 0,
        runtime_context: 190,
        user_messages: 640,
        assistant_text: 4100,
        assistant_thinking: 2800,
        tool_results: 34300,
    };
    assert_eq!(breakdown.system_total(), 2230);
    assert_eq!(breakdown.tools_total(), 3950);
    assert_eq!(breakdown.history_total(), 42030);
    assert_eq!(breakdown.total(), 48210);

    let known_view = SessionContextView {
        session_id: ses_id(),
        loaded: true,
        environment_source: EnvironmentSource::Live,
        model_id: "anthropic/claude-sonnet-4-5".into(),
        head_item_id: Some(ItemId::from_suffix("0025").unwrap()),
        record_seq: Sequence(34),
        prefix_hash: "sha256:4c8e91ab".into(),
        budget: ContextBudgetView {
            context_window: Some(200_000),
            max_output_tokens: Some(8_192),
            safety_reserve_tokens: Some(20_000),
            usable_input_tokens: Some(171_808),
            current_input_tokens: 48_210,
            source: BudgetSource::ProviderAnchored,
            utilization: Some(0.281),
            prune_at_tokens: Some(111_675),
            compact_at_tokens: Some(146_036),
            last_step_cache: Some(StepCacheStatsView {
                cache_read_tokens: 41_200,
                cache_write_tokens: 1_840,
                hit_rate: 0.89,
            }),
        },
        breakdown,
        system: vec![
            SystemBlockView {
                kind: SystemBlockKind::Base,
                path: None,
                count: None,
                tokens: 420,
                bytes: 1620,
                text: Some("You are rpi...".into()),
                cache_breakpoint: false,
            },
            SystemBlockView {
                kind: SystemBlockKind::AgentsMd,
                path: Some("/Users/dev/rpi/AGENTS.md".into()),
                count: None,
                tokens: 1430,
                bytes: 5120,
                text: Some("# rpi Agent Guide...".into()),
                cache_breakpoint: false,
            },
            SystemBlockView {
                kind: SystemBlockKind::SkillsCatalog,
                path: None,
                count: Some(2),
                tokens: 380,
                bytes: 1490,
                text: None,
                cache_breakpoint: true,
            },
        ],
        tools: ContextToolsView {
            total_count: 13,
            total_tokens: 3950,
            cache_breakpoint: true,
            groups: vec![
                ContextToolGroupView {
                    key: ToolGroupKey::Builtin,
                    count: 7,
                    tokens: 2100,
                    names: vec![
                        "bash".into(),
                        "edit".into(),
                        "find".into(),
                        "grep".into(),
                        "ls".into(),
                        "read".into(),
                        "write".into(),
                    ],
                },
                ContextToolGroupView {
                    key: ToolGroupKey::Mcp {
                        server: "github".into(),
                    },
                    count: 6,
                    tokens: 1850,
                    names: vec!["mcp__github__get_issue".into()],
                },
            ],
        },
        runtime: Vec::new(),
        nodes: vec![
            ContextNodeView {
                item_id: ItemId::from_suffix("0001").unwrap(),
                node_kind: NodeKind::User,
                status: ContextNodeStatus::Full,
                tokens: 42,
                delivery: Some(InputDelivery::Prompt),
                preview: Some("Inspect session owner deadlock".into()),
                thinking_status: None,
                tool_calls: Vec::new(),
                tool_name: None,
                origin: None,
                prune_reason: None,
                original_tokens: None,
                original_bytes: None,
                original_lines: None,
                artifact_id: None,
            },
            ContextNodeView {
                item_id: ItemId::from_suffix("0002").unwrap(),
                node_kind: NodeKind::Assistant,
                status: ContextNodeStatus::Full,
                tokens: 680,
                delivery: None,
                preview: None,
                thinking_status: Some(ThinkingStatus::Retained),
                tool_calls: vec!["read".into()],
                tool_name: None,
                origin: None,
                prune_reason: None,
                original_tokens: None,
                original_bytes: None,
                original_lines: None,
                artifact_id: None,
            },
            ContextNodeView {
                item_id: ItemId::from_suffix("0003").unwrap(),
                node_kind: NodeKind::ToolResult,
                status: ContextNodeStatus::Pruned,
                tokens: 36,
                delivery: None,
                preview: None,
                thinking_status: None,
                tool_calls: Vec::new(),
                tool_name: Some("read".into()),
                origin: Some(ToolOrigin::Builtin),
                prune_reason: Some(PruneReason::Superseded),
                original_tokens: Some(4236),
                original_bytes: None,
                original_lines: None,
                artifact_id: None,
            },
            ContextNodeView {
                item_id: ItemId::from_suffix("0018").unwrap(),
                node_kind: NodeKind::ToolResult,
                status: ContextNodeStatus::Truncated,
                tokens: 3200,
                delivery: None,
                preview: None,
                thinking_status: None,
                tool_calls: Vec::new(),
                tool_name: Some("bash".into()),
                origin: Some(ToolOrigin::Builtin),
                prune_reason: None,
                original_tokens: None,
                original_bytes: Some(121_240),
                original_lines: Some(1648),
                artifact_id: Some(ArtifactId::from_suffix("0007").unwrap()),
            },
        ],
    };

    let known_json = serde_json::to_value(&known_view).unwrap();
    assert_eq!(known_json["sessionId"], "ses_01");
    assert_eq!(known_json["headItemId"], "itm_0025");
    assert_eq!(known_json["recordSeq"], "34");
    assert_eq!(known_json["budget"]["source"], "provider_anchored");
    assert_eq!(known_json["budget"]["contextWindow"], 200_000);
    assert_eq!(known_json["budget"]["usableInputTokens"], 171_808);
    assert_eq!(known_json["budget"]["lastStepCache"]["hitRate"], 0.89);
    assert_eq!(known_json["system"][0]["kind"], "base");
    assert!(known_json["system"][0].get("cacheBreakpoint").is_none());
    assert_eq!(known_json["system"][1]["kind"], "agents_md");
    assert_eq!(known_json["system"][2]["kind"], "skills_catalog");
    assert_eq!(known_json["system"][2]["cacheBreakpoint"], true);
    assert_eq!(known_json["tools"]["groups"][0]["origin"], "builtin");
    assert_eq!(known_json["tools"]["groups"][1]["origin"], "mcp");
    assert_eq!(known_json["tools"]["groups"][1]["server"], "github");
    assert_eq!(known_json["nodes"][1]["thinkingStatus"], "retained");
    assert_eq!(known_json["nodes"][2]["status"], "pruned");
    assert_eq!(known_json["nodes"][2]["pruneReason"], "superseded");
    assert_eq!(known_json["nodes"][3]["status"], "truncated");
    assert_eq!(known_json["nodes"][3]["artifactId"], "art_0007");
    assert_eq!(
        serde_json::from_value::<SessionContextView>(known_json).unwrap(),
        known_view
    );

    // Unknown window model omits optional window/watermark fields and empty headItemId
    let unknown_view = SessionContextView {
        session_id: ses_id(),
        loaded: false,
        environment_source: EnvironmentSource::Unavailable,
        model_id: "local/custom-model".into(),
        head_item_id: None,
        record_seq: Sequence(2),
        prefix_hash: "sha256:deadbeef".into(),
        budget: ContextBudgetView {
            context_window: None,
            max_output_tokens: None,
            safety_reserve_tokens: None,
            usable_input_tokens: None,
            current_input_tokens: 6180,
            source: BudgetSource::Estimated,
            utilization: None,
            prune_at_tokens: None,
            compact_at_tokens: None,
            last_step_cache: None,
        },
        breakdown: ContextBreakdown::default(),
        system: Vec::new(),
        tools: ContextToolsView {
            total_count: 0,
            total_tokens: 0,
            cache_breakpoint: false,
            groups: Vec::new(),
        },
        runtime: Vec::new(),
        nodes: Vec::new(),
    };
    let unknown_json = serde_json::to_value(&unknown_view).unwrap();
    assert!(unknown_json.get("headItemId").is_none());
    assert!(unknown_json["budget"].get("contextWindow").is_none());
    assert!(unknown_json["budget"].get("safetyReserveTokens").is_none());
    assert!(unknown_json["budget"].get("usableInputTokens").is_none());
    assert!(unknown_json["budget"].get("utilization").is_none());
    assert!(unknown_json["budget"].get("pruneAtTokens").is_none());
    assert!(unknown_json["budget"].get("compactAtTokens").is_none());
    assert!(unknown_json["budget"].get("lastStepCache").is_none());
    assert_eq!(unknown_json["budget"]["currentInputTokens"], 6180);
    assert_eq!(unknown_json["budget"]["source"], "estimated");
    assert!(unknown_json["tools"].get("cacheBreakpoint").is_none());
    assert_eq!(
        serde_json::from_value::<SessionContextView>(unknown_json).unwrap(),
        unknown_view
    );

    // PruneSessionRequest & PruneSessionResponse
    let default_prune_req: PruneSessionRequest = serde_json::from_value(json!({})).unwrap();
    assert_eq!(default_prune_req, PruneSessionRequest::default());
    assert_eq!(serde_json::to_value(&default_prune_req).unwrap(), json!({}));

    let explicit_prune_req = PruneSessionRequest {
        protect_recent_tokens: Some(24_000),
    };
    let prune_req_json = serde_json::to_value(&explicit_prune_req).unwrap();
    assert_eq!(prune_req_json, json!({ "protectRecentTokens": 24_000 }));
    assert_eq!(
        serde_json::from_value::<PruneSessionRequest>(prune_req_json).unwrap(),
        explicit_prune_req
    );

    let prune_resp = PruneSessionResponse {
        pruned_count: 3,
        saved_tokens: 21_718,
        record_seq: Sequence(28),
    };
    let prune_resp_json = serde_json::to_value(&prune_resp).unwrap();
    assert_eq!(
        prune_resp_json,
        json!({
            "prunedCount": 3,
            "savedTokens": 21_718,
            "recordSeq": "28"
        })
    );
    assert_eq!(
        serde_json::from_value::<PruneSessionResponse>(prune_resp_json).unwrap(),
        prune_resp
    );

    // ModelOptionsPatch supports u64 maxTokens (> u32::MAX)
    let large_patch = ModelOptionsPatch {
        temperature: None,
        max_tokens: Some(5_000_000_000),
        reasoning: None,
    };
    let large_patch_json = serde_json::to_value(&large_patch).unwrap();
    assert_eq!(large_patch_json["maxTokens"], 5_000_000_000_u64);
    assert_eq!(
        serde_json::from_value::<ModelOptionsPatch>(large_patch_json).unwrap(),
        large_patch
    );
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_feature_generates_valid_openapi_3_1_document_for_all_types() {
    use utoipa::OpenApi;

    #[derive(OpenApi)]
    #[openapi(components(schemas(
        SessionId,
        RunId,
        ItemId,
        ApprovalId,
        ArtifactId,
        Sequence,
        Timestamp,
        ErrorType,
        ErrorCode,
        ApiErrorBody,
        ApiErrorEnvelope,
        ContentPart,
        Input,
        InputDelivery,
        Usage,
        SortOrder,
        ListMeta,
        ListPage<Session>,
        ListPage<Run>,
        ListPage<StepSummary>,
        ListPage<Item>,
        ListPage<ApprovalRequest>,
        ListPage<ModelInfo>,
        SessionStatus,
        WorkspaceIdentity,
        SessionOrigin,
        SessionKind,
        TitleSource,
        SessionStorage,
        ContextTrigger,
        NodeKind,
        ModelRef,
        Session,
        SessionTreeNode,
        SessionTreeView,
        SkillRef,
        ToolDeclaration,
        SessionResources,
        RunStatus,
        IncompleteReason,
        RequiredAction,
        Run,
        StepStatus,
        StepFinishReason,
        StepSummary,
        ItemStatus,
        MessagePhase,
        Item,
        ItemDelta,
        ToolOrigin,
        ApprovalKind,
        ApprovalDecision,
        ApprovalStatus,
        ApprovalScope,
        ApprovalRequest,
        ApprovalReply,
        RiskLevel,
        ResyncReason,
        SessionCloseReason,
        ServerEvent,
        ServerEventPayload,
        HealthResponse,
        ReadyResponse,
        ServerInfo,
        PublicConfig,
        ModelCapabilities,
        ModelInfo,
        SessionScopeFilter,
        ArchivedFilter,
        ReasoningEffort,
        ModelOptionsPatch,
        PermissionMode,
        PermissionEffect,
        SandboxMode,
        WorkspaceTrust,
        PolicyTier,
        PolicyRule,
        PermissionsConfig,
        EffectiveRule,
        SessionGrant,
        RepoPolicySummary,
        SessionPermissionsView,
        WorkspaceTrustAction,
        CreateSessionRequest,
        UpdateSessionRequest,
        OpenSessionRequest,
        RecoverySummary,
        OpenSessionResponse,
        CloseSessionRequest,
        CloseSessionResponse,
        ForkSessionRequest,
        CompactSessionRequest,
        CompactSessionResponse,
        CheckoutRequest,
        CheckoutResponse,
        ExpandSkillRequest,
        ExpandSkillResponse,
        StartRunRequest,
        EnqueueInputRequest,
        EnqueueInputResponse,
        ClearInputsResponse,
        ApprovalStatusFilter,
        ArtifactLinesPage,
        ResolveSessionPrefixResponse,
        ExportFormat,
        ExportedSession,
        GcOptions,
        GcReport,
        RepairTarget,
        TruncatedTailRecord,
        CorruptSessionRecord,
        RepairReport,
        BudgetSource,
        PruneReason,
        ToolGroupKey,
        SessionContextView,
        ContextBudgetView,
        StepCacheStatsView,
        ContextBreakdown,
        ContextBreakdownSummary,
        SystemBlockKind,
        SystemBlockView,
        ContextToolsView,
        ContextToolGroupView,
        ContextNodeStatus,
        ThinkingStatus,
        ContextNodeView,
        PruneSessionRequest,
        PruneSessionResponse,
    )))]
    struct ProtocolApiDoc;

    let doc = ProtocolApiDoc::openapi();
    let json = serde_json::to_value(&doc).expect("OpenAPI document must serialize to JSON");

    let version = json["openapi"]
        .as_str()
        .expect("openapi version string must be present");
    assert!(
        version.starts_with("3.1"),
        "expected OpenAPI 3.1.x, got {version}"
    );

    let schemas = json["components"]["schemas"]
        .as_object()
        .expect("components.schemas must be an object");

    for required_schema in [
        "SessionId",
        "RunId",
        "ItemId",
        "ApprovalId",
        "Sequence",
        "Timestamp",
        "Input",
        "ContentPart",
        "Usage",
        "Session",
        "Run",
        "StepSummary",
        "Item",
        "ItemDelta",
        "ApprovalRequest",
        "ServerEvent",
        "ServerEventPayload",
        "ApiErrorEnvelope",
        "ApiErrorBody",
        "ErrorCode",
        "ErrorType",
        "CreateSessionRequest",
        "UpdateSessionRequest",
        "ExpandSkillRequest",
        "ExpandSkillResponse",
        "StartRunRequest",
        "SessionContextView",
        "ContextBudgetView",
        "ContextBreakdown",
        "PruneSessionRequest",
        "PruneSessionResponse",
    ] {
        assert!(
            schemas.contains_key(required_schema),
            "missing schema `{required_schema}` in components.schemas"
        );
    }

    // Verify Input schema exposes oneOf [string, ContentPart[]]
    let input_schema = &schemas["Input"];
    let one_of = input_schema["oneOf"]
        .as_array()
        .expect("Input schema must be oneOf");
    assert_eq!(one_of.len(), 2);

    // Verify SessionId schema carries string type and pattern
    assert_eq!(schemas["SessionId"]["type"], "string");
    assert_eq!(schemas["SessionId"]["pattern"], "^ses_[A-Za-z0-9_-]+$");

    // Verify Sequence schema is string-encoded decimal
    assert_eq!(schemas["Sequence"]["type"], "string");
    assert_eq!(schemas["Sequence"]["pattern"], "^[0-9]+$");

    // Verify tagged enum variants and flattened ServerEvent emit camelCase property names in OpenAPI
    let content_part_str = serde_json::to_string(&schemas["ContentPart"]).unwrap();
    assert!(
        content_part_str.contains("\"mediaType\""),
        "ContentPart OpenAPI schema must use camelCase mediaType: {content_part_str}"
    );
    assert!(
        !content_part_str.contains("\"media_type\""),
        "ContentPart OpenAPI schema must not leak snake_case media_type: {content_part_str}"
    );

    let item_str = serde_json::to_string(&schemas["Item"]).unwrap();
    for expected_key in [
        "\"sessionId\"",
        "\"runId\"",
        "\"stepIndex\"",
        "\"callId\"",
        "\"toolName\"",
        "\"isError\"",
        "\"approvalId\"",
        "\"approvalOutcome\"",
        "\"retainedFromItemId\"",
        "\"createdAt\"",
    ] {
        assert!(
            item_str.contains(expected_key),
            "Item OpenAPI schema missing {expected_key}: {item_str}"
        );
    }
    for forbidden_key in [
        "\"session_id\"",
        "\"call_id\"",
        "\"tool_name\"",
        "\"retained_from_item_id\"",
    ] {
        assert!(
            !item_str.contains(forbidden_key),
            "Item OpenAPI schema leaked snake_case {forbidden_key}: {item_str}"
        );
    }

    let server_event_str = serde_json::to_string(&schemas["ServerEvent"]).unwrap();
    for expected_key in [
        "\"eventId\"",
        "\"timestamp\"",
        "\"sessionId\"",
        "\"eventSeq\"",
        "\"recordSeq\"",
    ] {
        assert!(
            server_event_str.contains(expected_key),
            "ServerEvent OpenAPI schema missing {expected_key}: {server_event_str}"
        );
    }

    let payload_str = serde_json::to_string(&schemas["ServerEventPayload"]).unwrap();
    for expected_key in [
        "\"stream.connected\"",
        "\"stream.resync_required\"",
        "\"pendingApprovals\"",
        "\"currentEventSeq\"",
        "\"currentRecordSeq\"",
        "\"modelId\"",
        "\"stepIndex\"",
        "\"context.pruned\"",
        "\"anchorItemId\"",
        "\"prunedCount\"",
        "\"savedTokens\"",
    ] {
        assert!(
            payload_str.contains(expected_key),
            "ServerEventPayload OpenAPI schema missing {expected_key}: {payload_str}"
        );
    }
    for forbidden_key in [
        "\"pending_approvals\"",
        "\"current_event_seq\"",
        "\"step_index\"",
    ] {
        assert!(
            !payload_str.contains(forbidden_key),
            "ServerEventPayload OpenAPI schema leaked snake_case {forbidden_key}: {payload_str}"
        );
    }

    // Verify every `$ref` inside `components.schemas` resolves to a registered component
    fn collect_refs<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    out.push(reference);
                }
                for v in map.values() {
                    collect_refs(v, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, out);
                }
            }
            _ => {}
        }
    }

    let mut refs = Vec::new();
    collect_refs(&json["components"]["schemas"], &mut refs);
    assert!(!refs.is_empty(), "expected component schema references");
    for reference in refs {
        let name = reference
            .strip_prefix("#/components/schemas/")
            .unwrap_or_else(|| panic!("unexpected $ref format: {reference}"));
        assert!(
            schemas.contains_key(name),
            "dangling $ref `{reference}` not found in components.schemas"
        );
    }
}
