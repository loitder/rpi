//! AI Safety Classifier / Guardian (`Auto` mode) types, prompt builder, heuristic baseline,
//! and fail-safe [`GuardianEvaluator`].

pub mod classifier;
pub mod types;

pub use classifier::{
    ClassifierFuture, GuardianEvaluator, HeuristicSafetyClassifier, SafetyClassifier,
    build_guardian_prompt, parse_guardian_verdict,
};
pub use types::{
    ClassifierDecision, ClassifierInput, ClassifierVerdict, DEFAULT_GUARDIAN_CONFIDENCE_THRESHOLD,
    DEFAULT_GUARDIAN_TIMEOUT_SECS, GuardianConfig, GuardianOutcome, GuardianPrompt,
};
