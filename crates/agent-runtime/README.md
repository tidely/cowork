# Agent runtime

The provider-independent session driver above `language-model`, `tool-runtime`,
and `agent-input`. It owns one conversation and one active run at a time. The
Cowork app runs one session per thread on it, through the `agent` crate. Who
owns which state, and why, is in
[docs/agent-architecture.md](../../docs/agent-architecture.md); read it before
changing the session.

## Building an agent

```rust,no_run
use agent_runtime::{Agent, AgentDefinition, AgentError};
use language_model::{LanguageModel, LanguageModelProvider};

async fn example(provider: impl LanguageModelProvider + 'static) -> Result<(), AgentError> {
    let definition = AgentDefinition::new(LanguageModel::new("model"))
        .instructions("Answer concisely.");
    let agent = Agent::builder(provider, definition).build()?;
    println!("{}", agent.prompt("Hello").await?.text());
    agent.close().await?;
    Ok(())
}
```

The managed `Agent` above is the simple API. Programs with their own sources,
inputs, tools, or approvals implement `AgentHost`, build the session with
`AgentBuilder::new(host, provider, definition)`, and start it with `spawn()` (or
`spawn_on(&runtime)` from outside Tokio, as Cowork does from GPUI). That returns
a `SessionHandle` for commands and an `AgentEvents` stream; nothing else needs
starting or joining. `crates/agent/examples/agent.rs` shows a host with tools,
approvals, a policy change, and a dynamic tool.

## The host

`AgentHost` is the application side of a session. Its associated types are the
request `Source`, the typed model-visible `Input`, the per-call `Access`, and the
live `Permissions`. `admit` sees every request with its source before the session
acts on it, `authorize` answers `Allow`, `Deny`, or `Ask` for one call, and
`describe_permissions` puts the policy in words for the model. `on_event` sees
each event on the session owner before anyone receives it, for state that must
not race the stream, and can ask to compact before the run's next request. A tool whose
`Context` is `T` registers when the host implements `AsRef<T>`.

`BasicHost` covers single-user programs, with `ToolPermissions` by tool name.
Its default refuses every call; `ToolPermissions::allow([...])`, `allow_all()`,
and `.ask_otherwise()` open it up. `Agent::builder` uses it.

## Requests

Everything that changes a session is a command struct sent through a
`SessionHandle`, wrapped in `Sourced { source, action }`. The source is
admitted before the action runs. The action's reply is its own result, and a
refused admission is `AdmissionError` around that result. `handle.request`
waits for
the reply (`Compact` once the summary is applied); `handle.run(...)` queues an
input and waits for the reply of the run that consumes it; `handle.post(command)`
sends without waiting, for `Drop` and other synchronous callbacks. The reply
receiver is dropped, so the session's `reply.send` returns `Err`.
`Agent::prompt` and `Agent::compact` use the agent's own source. Inputs follow
the delivery semantics of [agent-input](../agent-input/README.md); `Stop { run }`
pauses the queue until `Resume`.

Closing every handle drains accepted runnable work and stops the session;
`AgentEvents::finish` then returns the conversation plus any paused pending
inputs. `Shutdown` stops the active run and returns retained work. A runtime
shut down under the driver is hard teardown, without a terminal event, and
`finish` fails. A dropped `request` future does not withdraw a command already
sent. A handle kept where the session itself holds it keeps it running.

Every accepted tool call gets one correlated result, including denied and
undispatched calls; a stopped in-flight call's result says execution may have
started. No call is retried.

## Events

`AgentEvents` yields monotonic `AgentEvent`s and ends when the session stops.
Unread events buffer without bound; drop the stream if they don't matter. Work
that must happen before the session's next step belongs in
`AgentHost::on_event`, not in a stream consumer. `MessageCommitted` carries the
entry and its index, and a replica applies them with `Conversation::apply`.
Conversation appends validate a whole batch: IDs are unique, results match
outstanding calls, and no conversational message precedes the remaining results.
Model and tool streams must end cleanly after exactly one final event before
their content counts.

## Compaction

`model_messages()` is the current model context: the latest summary, then the
entries after it. Compaction never rewrites entries or drops their replay data;
`Compaction` records say which entries a summary replaces for inference.
`summarized_fraction` (default 0.7) is the share of the context the summary
replaces, cut where every tool call has its result. `Compact` requests it (with
`run`, only during that run; a request read after the run ended is refused), and
`trigger_bytes` (serialized context size, off by default) compacts automatically
at settled boundaries.

The summary request is a step's request with the context up to the cut as its
messages, followed by the summary instruction, so the provider serves it from the
prompt cache the last step left. Truncated, empty, tool-calling, stale, or
non-reducing summaries are rejected without changing either view, and failure is
reported as `CompactionFailed`, not a failed run.

## Persistence

Cowork does not use the JSONL log: it saves chats in SQLite (see
`docs/sqlite-storage.md`) and reuses only the `persistence::record` types
(`StoredEntry`, `StoredCompaction`) as the stored and wire form of entries. 
`persistence::JsonlLog` is for other programs: `JsonlLog::create` starts a log,
`JsonlLog::open` returns it with the `LoadedSession` that `AgentBuilder::resume`
continues, and the program records each event it reads from `AgentEvents`.

The log is a Tokio-backed writer; no operation waits for its writes, and
`finish().await` reports background failures.
`updates.jsonl` is the append-only transcript of every recorded event, including
across compaction. `chat_history.jsonl` is a derived model-context view, replaced
on compaction and rebuilt from the transcript on open. `persistence::load`
returns the full conversation and stored updates for replay. A torn last line is
ignored on load and removed on reopen, while complete corrupt lines or unknown
schemas are errors. Only one writer may own a directory.

Queued inputs, pending approvals, and delivered context snapshots are not
persisted. After a crash, `AgentBuilder::resume` settles calls the log
never saw start (`LoadedSession::started_calls`) as not run, since authorization
comes before dispatch; a call that may have started is refused and needs
explicit recovery. The runtime never re-executes a call.
