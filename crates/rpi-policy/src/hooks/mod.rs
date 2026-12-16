//! Programmable lifecycle hooks engine (`PreToolUse` and `PermissionRequest`).
//!
//! Supports local command subprocess hooks (stdin/stdout JSON) and HTTP webhook hooks
//! with strict fail-closed error handling, hard timeout and byte caps, tier-ordered execution
//! (`Managed` first), and mandatory re-normalization/re-evaluation on `ModifyInput`.

mod executor;
mod types;

pub use executor::HookExecutor;
pub use types::{
    CompiledHook, DEFAULT_HOOK_MAX_OUTPUT_BYTES, DEFAULT_HOOK_TIMEOUT_MS, HookEvent, HookHandler,
    HookPayload, MAX_HOOK_TIMEOUT_MS, MAX_MODIFY_INPUT_ITERATIONS, PermissionRequestHookOutput,
    PermissionRequestOutcome, PreToolUseHookOutput, PreToolUseOutcome,
};
