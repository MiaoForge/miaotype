//! Pure Rust core for MiaoType: configuration, 3-layer text pipeline,
//! ordered-span risk hints, and deterministic session state machine.

pub mod config;
pub mod glossary;
pub mod pipeline;
pub mod polish;
pub mod risk;
pub mod state;

pub use config::{
    Config, ConfigError, GlossaryConfig, PolishConfig, RedactedSecret, upsert_glossary_in_toml_file,
};
pub use glossary::{Layer1Output, apply_layer1, extract_learned_alias};
pub use pipeline::{PipelineResult, run_pipeline};
pub use polish::{
    FakePolishProvider, OpenAiCompatibleProvider, PolishDegradeReason, PolishOutcome,
    PolishProvider, PolishRequest, PolishResponse, SYSTEM_PROMPT, polish_with_fallback,
};
pub use risk::{ChangeDirection, RiskAssessment, RiskFinding, RiskKind, assess_risk};
pub use state::{
    Action, BlockedReason, ClipboardState, DeliveryOutcome, DeliveryPlan, Draft, Event,
    NotSentReason, Notice, SessionError, SessionId, SessionPhase, SessionStateMachine,
    StateMachineConfig, StatusSnapshot, TargetTrust, UnknownReason,
};
