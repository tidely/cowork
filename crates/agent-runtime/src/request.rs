//! Commands that change a session, each with its own reply.

use std::sync::Arc;

use actor_handle::{Action, ActorHandle, DeliveryError, Envelope};
use agent_input::{Admitted, Delivery, Input, InputId, Policy, RunId, StateError, Withdrawn};
use futures::channel::{mpsc, oneshot};
use language_model::{Content, LanguageModelProvider, Message, ToolCallId};

use crate::{
    ActionKind, AgentDefinition, AgentHost, Compaction, CompactionError, ConfigurationChange,
    DefinitionRevision, DynamicToolChange, Phase, RunError,
};

/// Why a command was refused before its action ran.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// The session has shut down and is not accepting commands.
    #[error("session owner has closed")]
    Closed,
    /// [`AgentHost::admit`] refused this source for this action.
    #[error("request rejected: {0}")]
    Rejected(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("request rejected: session is paused; resume before requesting another run")]
    Paused,
    #[error("request rejected: input renders no content")]
    Empty,
    #[error("request rejected: {0}")]
    Invalid(String),
    #[error(transparent)]
    State(#[from] StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EditInputError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    State(#[from] StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RemoveInputError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    State(#[from] StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RedirectInputError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    State(#[from] StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MoveInputError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    State(#[from] StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SourceClosedError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StopError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    /// `run` is not the active run, so the stop cannot cancel its successor.
    #[error("run is no longer active")]
    StaleRun,
    #[error(transparent)]
    State(StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResumeError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CompactError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    Failed(#[from] CompactionError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShutdownError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplaceDefinitionError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("request rejected: {0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigureError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DynamicToolsError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("request rejected: the session has no dynamic tools")]
    Unavailable,
    #[error("request rejected: {name} is already offered directly")]
    AlreadyOffered { name: String },
    #[error("request rejected: no dynamic tool named {name}")]
    Missing { name: String },
    #[error("request rejected: {0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResolveApprovalError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("no call {} is waiting for approval", .0.0)]
    NoApproval(ToolCallId),
}

/// Completion of a particular run, rather than an admission acknowledgement.
#[derive(Clone, Debug)]
pub struct Reply {
    pub run: RunId,
    pub message: Message,
}

impl Reply {
    pub fn text(&self) -> String {
        self.message
            .content
            .iter()
            .filter_map(|content| match content {
                Content::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>()
    }
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PromptError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("input was withdrawn before delivery")]
    Discarded,
    #[error("run {0} was stopped")]
    Stopped(RunId),
    #[error(transparent)]
    Failed(#[from] RunError),
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub run: Option<RunId>,
    pub phase: Phase,
    pub paused: bool,
    pub pending_inputs: usize,
    pub committed_entries: usize,
    pub revision: DefinitionRevision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    /// Allow this call, and this tool with the same access for the rest of
    /// the run (the host's `authorize` sees it in `grants`).
    AllowForRun,
    Deny(String),
}

pub(crate) type CompletionResponder = oneshot::Sender<Result<Reply, PromptError>>;
pub(crate) type CompactResponder = oneshot::Sender<Result<Compaction, CompactError>>;

pub(crate) trait Sourced<H: AgentHost> {
    const KIND: ActionKind;

    fn source(&self) -> &H::Source;
}

/// Admit model-visible input. `completion` is set by [`SessionHandle::run`]
/// and answered when the run that consumes the input finishes.
pub struct SubmitInput<H: AgentHost> {
    pub source: H::Source,
    pub id: InputId,
    pub payload: H::Input,
    pub delivery: Delivery,
    pub policy: Policy,
    pub completion: Option<CompletionResponder>,
}

impl<H: AgentHost> Action for SubmitInput<H> {
    type Reply = Result<Admitted<H::Source, H::Input>, InputError>;
}

impl<H: AgentHost> Sourced<H> for SubmitInput<H> {
    const KIND: ActionKind = ActionKind::SubmitInput;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct EditInput<H: AgentHost> {
    pub source: H::Source,
    pub id: InputId,
    pub payload: H::Input,
}

impl<H: AgentHost> Action for EditInput<H> {
    type Reply = Result<(), EditInputError>;
}

impl<H: AgentHost> Sourced<H> for EditInput<H> {
    const KIND: ActionKind = ActionKind::EditInput;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct RemoveInput<H: AgentHost> {
    pub source: H::Source,
    pub id: InputId,
}

impl<H: AgentHost> Action for RemoveInput<H> {
    type Reply = Result<Input<H::Source, H::Input>, RemoveInputError>;
}

impl<H: AgentHost> Sourced<H> for RemoveInput<H> {
    const KIND: ActionKind = ActionKind::RemoveInput;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Change a queued input's delivery, for example turning it into a steer.
pub struct RedirectInput<H: AgentHost> {
    pub source: H::Source,
    pub id: InputId,
    pub delivery: Delivery,
}

impl<H: AgentHost> Action for RedirectInput<H> {
    type Reply = Result<Admitted<H::Source, H::Input>, RedirectInputError>;
}

impl<H: AgentHost> Sourced<H> for RedirectInput<H> {
    const KIND: ActionKind = ActionKind::RedirectInput;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Reorder the ordinary queue. `before: None` moves the input to the end.
pub struct MoveInput<H: AgentHost> {
    pub source: H::Source,
    pub id: InputId,
    pub before: Option<InputId>,
}

impl<H: AgentHost> Action for MoveInput<H> {
    type Reply = Result<(), MoveInputError>;
}

impl<H: AgentHost> Sourced<H> for MoveInput<H> {
    const KIND: ActionKind = ActionKind::MoveInput;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// The source has closed: its producer-bound and ephemeral pending inputs
/// are withdrawn. Committed entries are never retracted.
pub struct SourceClosed<H: AgentHost> {
    pub source: H::Source,
}

impl<H: AgentHost> Action for SourceClosed<H> {
    type Reply = Result<Withdrawn<H::Source, H::Input>, SourceClosedError>;
}

impl<H: AgentHost> Sourced<H> for SourceClosed<H> {
    const KIND: ActionKind = ActionKind::SourceClosed;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Stop names a run, so a late stop can't cancel its successor. Pending work
/// stays queued and the queue pauses until [`Resume`].
pub struct Stop<H: AgentHost> {
    pub source: H::Source,
    pub run: RunId,
}

impl<H: AgentHost> Action for Stop<H> {
    type Reply = Result<(), StopError>;
}

impl<H: AgentHost> Sourced<H> for Stop<H> {
    const KIND: ActionKind = ActionKind::Stop;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct Resume<H: AgentHost> {
    pub source: H::Source,
}

impl<H: AgentHost> Action for Resume<H> {
    type Reply = Result<(), ResumeError>;
}

impl<H: AgentHost> Sourced<H> for Resume<H> {
    const KIND: ActionKind = ActionKind::Resume;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Compact at the next safe boundary. With `run`, only during that run: a
/// command read after it ended is refused rather than compacting while idle,
/// because an owner that asks from the run's events can't know whether the
/// run ends first. Without `run`, compact including while idle. The reply is
/// sent when the summary is applied or fails.
pub struct Compact<H: AgentHost> {
    pub source: H::Source,
    pub run: Option<RunId>,
}

impl<H: AgentHost> Action for Compact<H> {
    type Reply = Result<Compaction, CompactError>;
}

impl<H: AgentHost> Sourced<H> for Compact<H> {
    const KIND: ActionKind = ActionKind::Compact;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Stop the active run and accept no more commands.
pub struct Shutdown<H: AgentHost> {
    pub source: H::Source,
}

impl<H: AgentHost> Action for Shutdown<H> {
    type Reply = Result<(), ShutdownError>;
}

impl<H: AgentHost> Sourced<H> for Shutdown<H> {
    const KIND: ActionKind = ActionKind::Shutdown;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Replaces the definition whole. `provider` is needed only when the new
/// model is served by a different connection.
pub struct ReplaceDefinition<H: AgentHost> {
    pub source: H::Source,
    pub definition: AgentDefinition,
    pub provider: Option<Arc<dyn LanguageModelProvider>>,
}

impl<H: AgentHost> Action for ReplaceDefinition<H> {
    type Reply = Result<DefinitionRevision, ReplaceDefinitionError>;
}

impl<H: AgentHost> Sourced<H> for ReplaceDefinition<H> {
    const KIND: ActionKind = ActionKind::ReplaceDefinition;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct Configure<H: AgentHost> {
    pub source: H::Source,
    pub change: ConfigurationChange<H::Permissions>,
}

impl<H: AgentHost> Action for Configure<H> {
    type Reply = Result<(), ConfigureError>;
}

impl<H: AgentHost> Sourced<H> for Configure<H> {
    const KIND: ActionKind = ActionKind::Configure;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct DynamicTools<H: AgentHost> {
    pub source: H::Source,
    pub change: DynamicToolChange<H>,
}

impl<H: AgentHost> Action for DynamicTools<H> {
    type Reply = Result<(), DynamicToolsError>;
}

impl<H: AgentHost> Sourced<H> for DynamicTools<H> {
    const KIND: ActionKind = ActionKind::DynamicTools;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

pub struct ResolveApproval<H: AgentHost> {
    pub source: H::Source,
    pub call: ToolCallId,
    pub decision: ApprovalDecision,
}

impl<H: AgentHost> Action for ResolveApproval<H> {
    type Reply = Result<(), ResolveApprovalError>;
}

impl<H: AgentHost> Sourced<H> for ResolveApproval<H> {
    const KIND: ActionKind = ActionKind::ResolveApproval;

    fn source(&self) -> &H::Source {
        &self.source
    }
}

/// Read the session's current snapshot. Infallible, and answered while the
/// session is shutting down. [`SessionHandle::snapshot`] sends this.
pub struct ReadSnapshot;

impl Action for ReadSnapshot {
    type Reply = Snapshot;
}

/// The session owner's inbox. Callers send through [`SessionHandle`].
// Commands are handled one at a time. `ReplaceDefinition` is the large
// variant; boxing it would only shrink a queue that holds one message.
#[allow(clippy::large_enum_variant)]
pub enum Mailbox<H: AgentHost> {
    SubmitInput(Envelope<SubmitInput<H>>),
    EditInput(Envelope<EditInput<H>>),
    RemoveInput(Envelope<RemoveInput<H>>),
    RedirectInput(Envelope<RedirectInput<H>>),
    MoveInput(Envelope<MoveInput<H>>),
    SourceClosed(Envelope<SourceClosed<H>>),
    Stop(Envelope<Stop<H>>),
    Resume(Envelope<Resume<H>>),
    Compact(Envelope<Compact<H>>),
    Shutdown(Envelope<Shutdown<H>>),
    ReplaceDefinition(Envelope<ReplaceDefinition<H>>),
    Configure(Envelope<Configure<H>>),
    DynamicTools(Envelope<DynamicTools<H>>),
    ResolveApproval(Envelope<ResolveApproval<H>>),
    ReadSnapshot(Envelope<ReadSnapshot>),
}

impl<H: AgentHost> From<Envelope<SubmitInput<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<SubmitInput<H>>) -> Self {
        Self::SubmitInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<EditInput<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<EditInput<H>>) -> Self {
        Self::EditInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<RemoveInput<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<RemoveInput<H>>) -> Self {
        Self::RemoveInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<RedirectInput<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<RedirectInput<H>>) -> Self {
        Self::RedirectInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<MoveInput<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<MoveInput<H>>) -> Self {
        Self::MoveInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<SourceClosed<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<SourceClosed<H>>) -> Self {
        Self::SourceClosed(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Stop<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<Stop<H>>) -> Self {
        Self::Stop(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Resume<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<Resume<H>>) -> Self {
        Self::Resume(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Compact<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<Compact<H>>) -> Self {
        Self::Compact(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Shutdown<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<Shutdown<H>>) -> Self {
        Self::Shutdown(envelope)
    }
}

impl<H: AgentHost> From<Envelope<ReplaceDefinition<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<ReplaceDefinition<H>>) -> Self {
        Self::ReplaceDefinition(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Configure<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<Configure<H>>) -> Self {
        Self::Configure(envelope)
    }
}

impl<H: AgentHost> From<Envelope<DynamicTools<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<DynamicTools<H>>) -> Self {
        Self::DynamicTools(envelope)
    }
}

impl<H: AgentHost> From<Envelope<ResolveApproval<H>>> for Mailbox<H> {
    fn from(envelope: Envelope<ResolveApproval<H>>) -> Self {
        Self::ResolveApproval(envelope)
    }
}

impl<H: AgentHost> From<Envelope<ReadSnapshot>> for Mailbox<H> {
    fn from(envelope: Envelope<ReadSnapshot>) -> Self {
        Self::ReadSnapshot(envelope)
    }
}

/// A command endpoint, not a shared mutable session. All commands route
/// through the one owner, which serializes admission with run completion.
pub struct SessionHandle<H: AgentHost> {
    commands: ActorHandle<Mailbox<H>>,
}

impl<H: AgentHost> Clone for SessionHandle<H> {
    fn clone(&self) -> Self {
        Self {
            commands: self.commands.clone(),
        }
    }
}

impl<H: AgentHost> SessionHandle<H> {
    pub(crate) fn open() -> (Self, mpsc::UnboundedReceiver<Mailbox<H>>) {
        let (commands, receiver) = ActorHandle::new();
        (Self { commands }, receiver)
    }

    /// Sends `message` and waits for its reply.
    ///
    /// [`Compact`] answers once the summary is applied or fails. A dropped
    /// future does not withdraw a command already sent.
    pub async fn request<T>(&self, message: T) -> Result<T::Reply, DeliveryError>
    where
        T: Action,
        Mailbox<H>: From<Envelope<T>>,
    {
        self.commands.request(message).await
    }

    /// Queues `message` without waiting. `Drop` and GPUI callbacks use this.
    ///
    /// The reply receiver is dropped, so the session's `reply.send` returns
    /// `Err`. That is expected. The only failure is an actor that has closed.
    pub fn post<T>(&self, message: T) -> Result<(), DeliveryError>
    where
        T: Action,
        Mailbox<H>: From<Envelope<T>>,
    {
        self.commands.post(message)
    }

    /// Queues an input and waits for the run that consumes it. The owner
    /// binds the receipt before starting any work, so a fast run can't race it.
    pub async fn run(
        &self,
        source: H::Source,
        payload: H::Input,
        delivery: Delivery,
        policy: Policy,
    ) -> Result<Reply, PromptError> {
        let (completion, reply) = oneshot::channel();
        let admitted = self
            .request(SubmitInput {
                source,
                id: InputId::new(),
                payload,
                delivery,
                policy,
                completion: Some(completion),
            })
            .await
            .map_err(|_| InputError::from(AdmissionError::Closed))?;
        admitted?;
        reply
            .await
            .map_err(|_| InputError::from(AdmissionError::Closed))?
    }

    pub async fn snapshot(&self) -> Result<Snapshot, DeliveryError> {
        self.request(ReadSnapshot).await
    }
}
