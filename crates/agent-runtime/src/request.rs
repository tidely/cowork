//! Commands that change a session, each with its own reply.
//!
//! The host source and the admission check live on [`Sourced`]. The command
//! struct is only the action.

use std::{marker::PhantomData, sync::Arc};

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

/// The action [`AgentHost::admit`] sees. One associated constant, so a command
/// does not carry a source field of its own.
pub trait Kind {
    const KIND: ActionKind;
}

/// A command plus the source that must be admitted before it runs.
pub struct Sourced<H: AgentHost, A> {
    pub source: H::Source,
    pub action: A,
}

impl<H: AgentHost, A: Action + Kind> Action for Sourced<H, A> {
    type Reply = Result<A::Reply, AdmissionError>;
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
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
pub enum StopError {
    /// `run` is not the active run, so the stop cannot cancel its successor.
    #[error("run is no longer active")]
    StaleRun,
    #[error(transparent)]
    State(StateError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplaceDefinitionError {
    #[error("request rejected: {0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DynamicToolsError {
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
    Admission(#[from] AdmissionError),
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
pub(crate) type CompactResponder =
    oneshot::Sender<Result<Result<Compaction, CompactionError>, AdmissionError>>;

/// Admit model-visible input. `completion` is set by [`SessionHandle::run`]
/// and answered when the run that consumes the input finishes.
pub struct SubmitInput<H: AgentHost> {
    pub id: InputId,
    pub payload: H::Input,
    pub delivery: Delivery,
    pub policy: Policy,
    pub completion: Option<CompletionResponder>,
}

impl<H: AgentHost> Action for SubmitInput<H> {
    type Reply = Result<Admitted<H::Source, H::Input>, InputError>;
}

impl<H: AgentHost> Kind for SubmitInput<H> {
    const KIND: ActionKind = ActionKind::SubmitInput;
}

pub struct EditInput<H: AgentHost> {
    pub id: InputId,
    pub payload: H::Input,
}

impl<H: AgentHost> Action for EditInput<H> {
    type Reply = Result<(), StateError>;
}

impl<H: AgentHost> Kind for EditInput<H> {
    const KIND: ActionKind = ActionKind::EditInput;
}

/// The reply carries the host's input type, so the command stays generic
/// even though its fields do not mention `H`.
pub struct RemoveInput<H: AgentHost> {
    pub id: InputId,
    _host: PhantomData<H>,
}

impl<H: AgentHost> RemoveInput<H> {
    pub fn new(id: InputId) -> Self {
        Self {
            id,
            _host: PhantomData,
        }
    }
}

impl<H: AgentHost> Action for RemoveInput<H> {
    type Reply = Result<Input<H::Source, H::Input>, StateError>;
}

impl<H: AgentHost> Kind for RemoveInput<H> {
    const KIND: ActionKind = ActionKind::RemoveInput;
}

/// Change a queued input's delivery, for example turning it into a steer.
/// Generic for the same reason as [`RemoveInput`].
pub struct RedirectInput<H: AgentHost> {
    pub id: InputId,
    pub delivery: Delivery,
    _host: PhantomData<H>,
}

impl<H: AgentHost> RedirectInput<H> {
    pub fn new(id: InputId, delivery: Delivery) -> Self {
        Self {
            id,
            delivery,
            _host: PhantomData,
        }
    }
}

impl<H: AgentHost> Action for RedirectInput<H> {
    type Reply = Result<Admitted<H::Source, H::Input>, StateError>;
}

impl<H: AgentHost> Kind for RedirectInput<H> {
    const KIND: ActionKind = ActionKind::RedirectInput;
}

/// Reorder the ordinary queue. `before: None` moves the input to the end.
pub struct MoveInput {
    pub id: InputId,
    pub before: Option<InputId>,
}

impl Action for MoveInput {
    type Reply = Result<(), StateError>;
}

impl Kind for MoveInput {
    const KIND: ActionKind = ActionKind::MoveInput;
}

/// The admitted source has closed: its producer-bound and ephemeral pending
/// inputs are withdrawn. Committed entries are never retracted. Generic
/// because the reply names the host's input type.
pub struct SourceClosed<H: AgentHost> {
    _host: PhantomData<H>,
}

impl<H: AgentHost> SourceClosed<H> {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<H: AgentHost> Default for SourceClosed<H> {
    fn default() -> Self {
        Self { _host: PhantomData }
    }
}

impl<H: AgentHost> Action for SourceClosed<H> {
    type Reply = Withdrawn<H::Source, H::Input>;
}

impl<H: AgentHost> Kind for SourceClosed<H> {
    const KIND: ActionKind = ActionKind::SourceClosed;
}

/// Stop names a run, so a late stop can't cancel its successor. Pending work
/// stays queued and the queue pauses until [`Resume`].
pub struct Stop {
    pub run: RunId,
}

impl Action for Stop {
    type Reply = Result<(), StopError>;
}

impl Kind for Stop {
    const KIND: ActionKind = ActionKind::Stop;
}

pub struct Resume;

impl Action for Resume {
    type Reply = ();
}

impl Kind for Resume {
    const KIND: ActionKind = ActionKind::Resume;
}

/// Compact at the next safe boundary. With `run`, only during that run: a
/// command read after it ended is refused rather than compacting while idle,
/// because an owner that asks from the run's events can't know whether the
/// run ends first. Without `run`, compact including while idle. The reply is
/// sent when the summary is applied or fails.
pub struct Compact {
    pub run: Option<RunId>,
}

impl Action for Compact {
    type Reply = Result<Compaction, CompactionError>;
}

impl Kind for Compact {
    const KIND: ActionKind = ActionKind::Compact;
}

/// Stop the active run and accept no more commands.
pub struct Shutdown;

impl Action for Shutdown {
    type Reply = ();
}

impl Kind for Shutdown {
    const KIND: ActionKind = ActionKind::Shutdown;
}

/// Replaces the definition whole. `provider` is needed only when the new
/// model is served by a different connection.
pub struct ReplaceDefinition {
    pub definition: AgentDefinition,
    pub provider: Option<Arc<dyn LanguageModelProvider>>,
}

impl Action for ReplaceDefinition {
    type Reply = Result<DefinitionRevision, ReplaceDefinitionError>;
}

impl Kind for ReplaceDefinition {
    const KIND: ActionKind = ActionKind::ReplaceDefinition;
}

pub struct Configure<H: AgentHost> {
    pub change: ConfigurationChange<H::Permissions>,
}

impl<H: AgentHost> Action for Configure<H> {
    type Reply = ();
}

impl<H: AgentHost> Kind for Configure<H> {
    const KIND: ActionKind = ActionKind::Configure;
}

pub struct DynamicTools<H: AgentHost> {
    pub change: DynamicToolChange<H>,
}

impl<H: AgentHost> Action for DynamicTools<H> {
    type Reply = Result<(), DynamicToolsError>;
}

impl<H: AgentHost> Kind for DynamicTools<H> {
    const KIND: ActionKind = ActionKind::DynamicTools;
}

pub struct ResolveApproval {
    pub call: ToolCallId,
    pub decision: ApprovalDecision,
}

impl Action for ResolveApproval {
    type Reply = Result<(), ResolveApprovalError>;
}

impl Kind for ResolveApproval {
    const KIND: ActionKind = ActionKind::ResolveApproval;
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
    SubmitInput(Envelope<Sourced<H, SubmitInput<H>>>),
    EditInput(Envelope<Sourced<H, EditInput<H>>>),
    RemoveInput(Envelope<Sourced<H, RemoveInput<H>>>),
    RedirectInput(Envelope<Sourced<H, RedirectInput<H>>>),
    MoveInput(Envelope<Sourced<H, MoveInput>>),
    SourceClosed(Envelope<Sourced<H, SourceClosed<H>>>),
    Stop(Envelope<Sourced<H, Stop>>),
    Resume(Envelope<Sourced<H, Resume>>),
    Compact(Envelope<Sourced<H, Compact>>),
    Shutdown(Envelope<Sourced<H, Shutdown>>),
    ReplaceDefinition(Envelope<Sourced<H, ReplaceDefinition>>),
    Configure(Envelope<Sourced<H, Configure<H>>>),
    DynamicTools(Envelope<Sourced<H, DynamicTools<H>>>),
    ResolveApproval(Envelope<Sourced<H, ResolveApproval>>),
    ReadSnapshot(Envelope<ReadSnapshot>),
}

impl<H: AgentHost> From<Envelope<Sourced<H, SubmitInput<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, SubmitInput<H>>>) -> Self {
        Self::SubmitInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, EditInput<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, EditInput<H>>>) -> Self {
        Self::EditInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, RemoveInput<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, RemoveInput<H>>>) -> Self {
        Self::RemoveInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, RedirectInput<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, RedirectInput<H>>>) -> Self {
        Self::RedirectInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, MoveInput>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, MoveInput>>) -> Self {
        Self::MoveInput(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, SourceClosed<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, SourceClosed<H>>>) -> Self {
        Self::SourceClosed(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, Stop>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, Stop>>) -> Self {
        Self::Stop(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, Resume>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, Resume>>) -> Self {
        Self::Resume(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, Compact>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, Compact>>) -> Self {
        Self::Compact(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, Shutdown>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, Shutdown>>) -> Self {
        Self::Shutdown(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, ReplaceDefinition>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, ReplaceDefinition>>) -> Self {
        Self::ReplaceDefinition(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, Configure<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, Configure<H>>>) -> Self {
        Self::Configure(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, DynamicTools<H>>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, DynamicTools<H>>>) -> Self {
        Self::DynamicTools(envelope)
    }
}

impl<H: AgentHost> From<Envelope<Sourced<H, ResolveApproval>>> for Mailbox<H> {
    fn from(envelope: Envelope<Sourced<H, ResolveApproval>>) -> Self {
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
            .request(Sourced {
                source,
                action: SubmitInput {
                    id: InputId::new(),
                    payload,
                    delivery,
                    policy,
                    completion: Some(completion),
                },
            })
            .await
            .map_err(|_| AdmissionError::Closed)?;
        let admitted = admitted?;
        admitted?;
        reply.await.map_err(|_| AdmissionError::Closed)?
    }

    /// Whether the session has stopped taking commands: it is shutting down
    /// or has stopped. A newer session's handle is never closed by this one.
    pub fn is_closed(&self) -> bool {
        self.commands.is_closed()
    }

    pub async fn snapshot(&self) -> Result<Snapshot, DeliveryError> {
        self.request(ReadSnapshot).await
    }
}
