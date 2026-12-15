use std::{
    collections::HashSet,
    num::NonZeroUsize,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use agent_input::{Delivery, Fallback, Lifetime, Policy, QueueAccess};
use futures::{
    Stream,
    channel::{mpsc, oneshot},
};
use language_model::{LanguageModelProvider, ToolCallId};
use tool_runtime::{Tool, ToolError, ToolRegistry};

use crate::{
    AdmissionError, AgentDefinition, AgentEvent, AgentHost, BasicHost, Compact, Compaction,
    CompactionError, CompactionPolicy, Configuration, ContextSection, Conversation, DeliveryError,
    PromptError, Reply, Sampling, SessionError, SessionHandle, SessionResult, Shutdown, Sourced,
    context::ErasedSection, persistence::LoadedSession, session::AgentSession, tools::HostRegistry,
};

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Prompt(#[from] PromptError),
    #[error(transparent)]
    Delivery(#[from] DeliveryError),
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    Compact(#[from] CompactionError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error("the session driver stopped before returning")]
    Driver,
}

/// A short conversation or an unhelpful summary is an unchanged view, not a
/// failed operation. Other errors (transport, cancellation) remain errors.
#[derive(Debug)]
pub enum CompactionOutcome {
    Applied(Box<Compaction>),
    Unchanged(CompactionError),
}

enum Restore<S> {
    Settled {
        conversation: Conversation<S>,
        next_sequence: u64,
    },
    Interrupted {
        conversation: Conversation<S>,
        next_sequence: u64,
        started: HashSet<ToolCallId>,
    },
}

/// Builds a session and starts it with [`spawn`](Self::spawn). Defaults:
/// tools are refused unless permitted, 16 steps per run, 4096 output tokens
/// per request, manual compaction only, dynamic tools offered.
pub struct AgentBuilder<H: AgentHost> {
    host: Arc<H>,
    provider: Arc<dyn LanguageModelProvider>,
    definition: AgentDefinition,
    configuration: Configuration<H::Permissions>,
    registry: HostRegistry<H>,
    dynamic_tools: bool,
    sections: Vec<Box<dyn ErasedSection<H>>>,
    restore: Option<Restore<H::Source>>,
}

impl<H: AgentHost> AgentBuilder<H> {
    pub fn new(
        host: Arc<H>,
        provider: Arc<dyn LanguageModelProvider>,
        definition: AgentDefinition,
    ) -> Self
    where
        H::Permissions: Default,
    {
        Self {
            host,
            provider,
            definition,
            configuration: Configuration::default(),
            registry: HostRegistry::<H>::default(),
            dynamic_tools: true,
            sections: Vec::new(),
            restore: None,
        }
    }

    /// Offers a tool in every request, in the order tools are added, for the
    /// session's whole life, so the prompt prefix stays cacheable. Tools that
    /// come and go are dynamic tools
    /// ([`DynamicToolChange`](crate::DynamicToolChange)).
    pub fn tool<T>(mut self, tool: T) -> Result<Self, ToolError>
    where
        T: Tool,
        H: AsRef<T::Context>,
        H::Access: From<T::Access>,
    {
        self.registry.register(tool)?;
        Ok(self)
    }

    /// Replaces the tools added so far with `registry`'s, in its order.
    pub fn tools(mut self, registry: ToolRegistry<H, H::Access>) -> Self {
        self.registry = registry;
        self
    }

    /// Leaves out `search_tools` and `call_tool`: the session has only the
    /// tools added here, and refuses dynamic tools.
    pub fn without_dynamic_tools(mut self) -> Self {
        self.dynamic_tools = false;
        self
    }

    pub fn configuration(mut self, configuration: Configuration<H::Permissions>) -> Self {
        self.configuration = configuration;
        self
    }

    pub fn permissions(mut self, permissions: H::Permissions) -> Self {
        self.configuration.permissions = permissions;
        self
    }

    pub fn sampling(mut self, sampling: Sampling) -> Self {
        self.configuration.sampling = sampling;
        self
    }

    pub fn max_steps(mut self, limit: NonZeroUsize) -> Self {
        self.configuration.max_steps = limit;
        self
    }

    pub fn compaction(mut self, policy: CompactionPolicy) -> Self {
        self.configuration.compaction = policy;
        self
    }

    /// Adds a host context section, rendered after the built-in ones.
    pub fn section(mut self, section: impl ContextSection<H>) -> Self {
        self.sections.push(Box::new(section));
        self
    }

    /// Continues a saved conversation whose calls all have results; `spawn`
    /// refuses one that doesn't. Event sequences continue at `next_sequence`.
    pub fn conversation(
        mut self,
        conversation: Conversation<H::Source>,
        next_sequence: u64,
    ) -> Self {
        self.restore = Some(Restore::Settled {
            conversation,
            next_sequence,
        });
        self
    }

    /// Continues a session loaded from its log, which may have stopped
    /// without settling its calls (a crash). A call that never started, as it
    /// was waiting for approval or behind another call, is settled as not
    /// run: authorization comes before dispatch, so it had no effect. `spawn`
    /// refuses a call that may have started; it needs explicit recovery,
    /// never re-execution.
    pub fn resume(mut self, loaded: LoadedSession<H::Source>) -> Self {
        let started = loaded.started_calls();
        self.restore = Some(Restore::Interrupted {
            conversation: loaded.conversation,
            next_sequence: loaded.next_sequence,
            started,
        });
        self
    }

    /// Starts the session on the current Tokio runtime; see
    /// [`spawn_on`](Self::spawn_on).
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn spawn(self) -> Result<(SessionHandle<H>, AgentEvents<H>), SessionError> {
        self.spawn_on(&tokio::runtime::Handle::current())
    }

    /// Validates everything, then starts the session's driver on `runtime`.
    /// The handle sends it commands; the events say what it did, in order,
    /// and end when it has stopped. Closing every handle drains accepted work
    /// and stops it; so does `Shutdown`, after stopping the active run.
    pub fn spawn_on(
        self,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(SessionHandle<H>, AgentEvents<H>), SessionError> {
        let (session, handle) = self.session()?;
        let (sender, events) = mpsc::unbounded();
        let (finished, result) = oneshot::channel();
        runtime.spawn(async move {
            let result = session
                .run(move |event| {
                    // Nobody listening is not the session's concern.
                    let _ = sender.unbounded_send(event);
                })
                .await;
            let _ = finished.send(result);
        });
        Ok((handle, AgentEvents { events, result }))
    }

    pub(crate) fn session(self) -> Result<(AgentSession<H>, SessionHandle<H>), SessionError> {
        let (mut session, handle) = AgentSession::new(
            self.host,
            self.provider,
            self.definition,
            self.configuration,
            self.registry,
        )?;
        if !self.dynamic_tools {
            session = session.without_dynamic_tools();
        }
        session = session.with_sections(self.sections);
        session = match self.restore {
            None => session,
            Some(Restore::Settled {
                conversation,
                next_sequence,
            }) => session.with_conversation(conversation, next_sequence)?,
            Some(Restore::Interrupted {
                conversation,
                next_sequence,
                started,
            }) => session.with_interrupted_conversation(conversation, next_sequence, |call| {
                started.contains(call)
            })?,
        };
        Ok((session, handle))
    }
}

/// A session's events, in order. The stream ends once the session has
/// stopped; unread events wait in an unbounded buffer, so read them, or drop
/// the stream when they don't matter.
pub struct AgentEvents<H: AgentHost> {
    events: mpsc::UnboundedReceiver<AgentEvent<H>>,
    result: oneshot::Receiver<SessionResult<H>>,
}

impl<H: AgentHost> AgentEvents<H> {
    /// Waits for the session to stop, discarding unread events, and returns
    /// what it ended with. Fails if its driver was dropped (its runtime shut
    /// down) or panicked.
    pub async fn finish(self) -> Result<SessionResult<H>, AgentError> {
        drop(self.events);
        self.result.await.map_err(|_| AgentError::Driver)
    }
}

impl<H: AgentHost> Stream for AgentEvents<H> {
    type Item = AgentEvent<H>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.events).poll_next(cx)
    }
}

impl Agent<BasicHost> {
    /// A single-user agent: string prompts from source `"user"`.
    pub fn builder(
        provider: impl LanguageModelProvider + 'static,
        definition: AgentDefinition,
    ) -> AgentBuilder<BasicHost> {
        AgentBuilder::new(Arc::new(BasicHost), Arc::new(provider), definition)
    }
}

impl AgentBuilder<BasicHost> {
    /// Starts an [`Agent`] whose prompts come from `"user"`.
    pub fn build(self) -> Result<Agent, SessionError> {
        Agent::spawn(self, "user".into())
    }
}

/// A session for programs that prompt from one source in sequence. The handle
/// remains available for other sources, steering, approvals, and state
/// changes. Dropping it requests shutdown; `close` waits for it.
pub struct Agent<H: AgentHost = BasicHost> {
    handle: SessionHandle<H>,
    events: Option<AgentEvents<H>>,
    source: H::Source,
    input_policy: Policy,
}

impl<H: AgentHost> Agent<H> {
    /// Starts `builder`'s session on the current Tokio runtime. `source` is
    /// the source of this agent's own prompts and requests.
    pub fn spawn(builder: AgentBuilder<H>, source: H::Source) -> Result<Self, SessionError> {
        let (handle, events) = builder.spawn()?;
        Ok(Self {
            handle,
            events: Some(events),
            source,
            input_policy: Policy {
                access: QueueAccess::Protected,
                fallback: Fallback::Queue,
                lifetime: Lifetime::Retain,
            },
        })
    }

    /// The policy of inputs sent by [`prompt`](Self::prompt).
    pub fn with_input_policy(mut self, policy: Policy) -> Self {
        self.input_policy = policy;
        self
    }

    pub fn handle(&self) -> SessionHandle<H> {
        self.handle.clone()
    }

    /// The session's events so far and to come. They buffer until read.
    pub fn events(&mut self) -> &mut AgentEvents<H> {
        self.events.as_mut().expect("events until close")
    }

    /// Queues a prompt and waits for the reply of the run that consumes it.
    pub async fn prompt(&self, payload: impl Into<H::Input>) -> Result<Reply, AgentError> {
        Ok(self
            .handle
            .run(
                self.source.clone(),
                payload.into(),
                Delivery::Queue,
                self.input_policy,
            )
            .await?)
    }

    pub async fn compact(&self) -> Result<CompactionOutcome, AgentError> {
        match self
            .handle
            .request(Sourced {
                source: self.source.clone(),
                action: Compact { run: None },
            })
            .await?
        {
            Ok(Ok(compaction)) => Ok(CompactionOutcome::Applied(Box::new(compaction))),
            Ok(Err(error @ (CompactionError::NothingToCompact | CompactionError::NotSmaller))) => {
                Ok(CompactionOutcome::Unchanged(error))
            }
            Ok(Err(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Stops accepting work, settles the active run, and waits for the
    /// session to stop.
    pub async fn close(mut self) -> Result<SessionResult<H>, AgentError> {
        let _ = self.handle.post(Sourced {
            source: self.source.clone(),
            action: Shutdown,
        });
        self.events
            .take()
            .expect("events until close")
            .finish()
            .await
    }
}

impl<H: AgentHost> Drop for Agent<H> {
    fn drop(&mut self) {
        if self.events.is_some() {
            let _ = self.handle.post(Sourced {
                source: self.source.clone(),
                action: Shutdown,
            });
        }
    }
}
