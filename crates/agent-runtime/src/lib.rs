#![doc = include_str!("../README.md")]

mod agent;
mod compaction;
mod configuration;
pub mod context;
mod conversation;
mod definition;
mod executor;
mod host;
mod model;
pub mod persistence;
mod request;
mod session;
mod tools;

pub use actor_handle::DeliveryError;
pub use agent::{Agent, AgentBuilder, AgentError, AgentEvents, CompactionOutcome};
pub use compaction::{Compaction, CompactionError, CompactionPlan, CompactionPolicy};
pub use configuration::{Configuration, ConfigurationChange, Sampling};
pub use context::{ContextSection, SessionView};
pub use conversation::{Conversation, ConversationError, Entry, Origin};
pub use definition::{AgentDefinition, DefinitionRevision};
pub use host::{
    ActionKind, AgentHost, BasicHost, CallAuthorization, Decision, Followup, Grant, RenderInput,
    ToolPermissions,
};
pub use request::{
    AdmissionError, ApprovalDecision, Compact, Configure, DynamicTools, DynamicToolsError,
    EditInput, InputError, Kind, Mailbox, MoveInput, PromptError, ReadSnapshot, RedirectInput,
    RemoveInput, ReplaceDefinition, ReplaceDefinitionError, Reply, ResolveApproval,
    ResolveApprovalError, Resume, SessionHandle, Shutdown, Snapshot, SourceClosed, Sourced, Stop,
    StopError, SubmitInput,
};
pub use session::{
    AgentEvent, DiscardReason, EventKind, Phase, RunError, SessionError, SessionResult,
};
pub use tools::{CALL_TOOL, DynamicToolChange, SEARCH_TOOLS};

// Re-exported so hosts need not depend on these crates for common types.
pub use agent_input::{
    Delivery, Fallback, Input, InputId, Lifetime, Policy, QueueAccess, RunId, RunOutcome,
};

#[cfg(test)]
mod tests;
