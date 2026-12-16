//! Stateless deterministic policy evaluation engine (`policy-engine`) and safe rule suggester.

mod evaluator;
mod suggester;

pub use evaluator::{DefaultPolicyEngine, PolicyEngine, PolicyEvalInput};
pub use suggester::{
    NO_WILDCARD_PERSIST_BLACKLIST, RuleSuggester, SAFE_SUBCOMMAND_TOOLS, SuggestedApproval,
};
