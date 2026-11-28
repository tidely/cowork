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
pub use agent::{Agent, AgentBuilder, AgentError, CompactionOutcome};
pub use compaction::{Compaction, CompactionError, CompactionPlan, CompactionPolicy};
pub use configuration::{Configuration, ConfigurationChange, Sampling};
pub use context::{ContextSection, SessionView};
pub use conversation::{Conversation, ConversationError, Entry, Origin};
pub use definition::{AgentDefinition, DefinitionRevision};
pub use host::{
    ActionKind, AgentHost, BasicHost, CallAuthorization, Decision, Grant, RenderInput,
    ToolPermissions,
};
pub use request::{
    AdmissionError, ApprovalDecision, Compact, CompactError, Configure, ConfigureError,
    DynamicTools, DynamicToolsError, EditInput, EditInputError, InputError, Mailbox, MoveInput,
    MoveInputError, PromptError, ReadSnapshot, RedirectInput, RedirectInputError, RemoveInput,
    RemoveInputError, ReplaceDefinition, ReplaceDefinitionError, Reply, ResolveApproval,
    ResolveApprovalError, Resume, ResumeError, SessionHandle, Shutdown, ShutdownError, Snapshot,
    SourceClosed, SourceClosedError, Stop, StopError, SubmitInput,
};
pub use session::{
    AgentEvent, AgentSession, DiscardReason, EventKind, Phase, RunError, SessionError,
    SessionResult,
};
pub use tools::{CALL_TOOL, DynamicToolChange, SEARCH_TOOLS};

// Re-exported so hosts need not depend on these crates for common types.
pub use agent_input::{
    Delivery, Fallback, Input, InputId, Lifetime, Policy, QueueAccess, RunId, RunOutcome,
};

#[cfg(test)]
mod tests;
