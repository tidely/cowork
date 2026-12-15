//! The managed `Agent` with `BasicHost`: prompts, permissions, compaction,
//! storage, and shutdown.

use super::persistence::Directory;
use super::state::Echo;
use super::*;

fn agent_builder() -> (
    AgentBuilder<BasicHost>,
    mpsc::UnboundedReceiver<SamplingRequest>,
) {
    let (provider, requests) = test_provider();
    let definition = AgentDefinition::new(LanguageModel::new("scripted")).instructions("Use echo.");
    let builder = AgentBuilder::new(Arc::new(BasicHost), provider, definition)
        .tool(Echo)
        .unwrap();
    (builder, requests)
}

async fn prompt_and_answer(
    agent: &Agent,
    requests: &mut mpsc::UnboundedReceiver<SamplingRequest>,
    prompt: &str,
    answer: &str,
) -> Reply {
    let model = async {
        respond(recv(requests).await, text(answer));
    };
    let (reply, ()) =
        tokio::time::timeout(WAIT, async { futures::join!(agent.prompt(prompt), model) })
            .await
            .unwrap();
    reply.unwrap()
}

#[tokio::test]
async fn tools_run_only_when_permitted_and_the_model_is_told_which() {
    for allowed in [false, true] {
        let (builder, mut requests) = agent_builder();
        let builder = if allowed {
            builder.permissions(ToolPermissions::allow(["echo"]))
        } else {
            builder
        };
        let agent = builder.build().unwrap();
        let model = async move {
            let first = recv(&mut requests).await;
            let Content::Text { text: note } = &first.request.messages[0].content[0] else {
                panic!()
            };
            let expected = if allowed {
                "All tools run without approval."
            } else {
                "Calls to any tool are refused."
            };
            assert!(note.contains(expected), "{note}");
            respond(first, calls(vec![tool_call("echo", json!({"text": "hi"}))]));
            let next = recv(&mut requests).await;
            let result = result_of(next.request.messages.last().unwrap());
            assert_eq!(result.is_error, !allowed);
            respond(next, text("done"));
        };
        let (reply, ()) = tokio::time::timeout(WAIT, async {
            futures::join!(agent.prompt("echo hi"), model)
        })
        .await
        .unwrap();
        assert_eq!(reply.unwrap().text(), "done");
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn concurrent_prompts_each_receive_their_own_reply() {
    let (builder, mut requests) = agent_builder();
    let agent = builder.build().unwrap();
    let model = async move {
        respond(recv(&mut requests).await, text("first reply"));
        respond(recv(&mut requests).await, text("second reply"));
    };
    let (first, second, ()) = tokio::time::timeout(WAIT, async {
        futures::join!(agent.prompt("first"), agent.prompt("second"), model)
    })
    .await
    .unwrap();
    assert_eq!(first.unwrap().text(), "first reply");
    assert_eq!(second.unwrap().text(), "second reply");
    agent.close().await.unwrap();
}

#[tokio::test]
async fn stopped_prompts_pause_the_queue_until_resumed() {
    let (builder, mut requests) = agent_builder();
    let agent = builder.build().unwrap();
    {
        let prompt = agent.prompt("work");
        futures::pin_mut!(prompt);
        assert!(prompt.as_mut().now_or_never().is_none());
        let request = recv(&mut requests).await;
        let run = agent.handle().snapshot().await.unwrap().run.unwrap();
        agent
            .handle()
            .request(Sourced {
                source: "user".into(),
                action: Stop { run },
            })
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(
            prompt.await,
            Err(AgentError::Prompt(PromptError::Stopped(id))) if id == run
        ));
        assert!(request.response.is_closed());
    }
    assert!(matches!(
        agent.prompt("paused").await,
        Err(AgentError::Prompt(PromptError::Input(InputError::Paused)))
    ));
    agent
        .handle()
        .request(Sourced {
            source: "user".into(),
            action: Resume,
        })
        .await
        .unwrap()
        .unwrap();
    let reply = prompt_and_answer(&agent, &mut requests, "resume", "resumed").await;
    assert_eq!(reply.text(), "resumed");
    agent.close().await.unwrap();
}

#[tokio::test]
async fn compaction_distinguishes_unchanged_from_operational_failure() {
    let (builder, mut requests) = agent_builder();
    let agent = builder.build().unwrap();
    assert!(matches!(
        agent.compact().await.unwrap(),
        CompactionOutcome::Unchanged(CompactionError::NothingToCompact)
    ));
    prompt_and_answer(&agent, &mut requests, "first", "answer").await;
    let model = async move {
        let request = recv(&mut requests).await;
        let error = Err(language_model::Error::Transport("offline".into()));
        assert!(request.response.send(stream::iter([error]).boxed()).is_ok());
    };
    let (result, ()) = tokio::time::timeout(WAIT, async { futures::join!(agent.compact(), model) })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(AgentError::Compact(CompactionError::Model(_)))
    ));
    agent.close().await.unwrap();
}

/// Records every event until the session stops, as a program keeping a log
/// does with the stream.
async fn record_until_stopped(
    log: crate::persistence::JsonlLog,
    mut events: AgentEvents<BasicHost>,
) -> SessionResult<BasicHost> {
    while let Some(event) = events.next().await {
        log.record(&event).unwrap();
    }
    log.finish().await.unwrap();
    events.finish().await.unwrap()
}

#[tokio::test]
async fn a_logged_session_resumes_with_provenance() {
    let directory = Directory::new();
    let log = crate::persistence::JsonlLog::create(&directory.0, &Conversation::<String>::new(), 0)
        .await
        .unwrap();
    let (builder, mut requests) = agent_builder();
    let (handle, events) = builder.spawn().unwrap();
    let recorder = tokio::spawn(record_until_stopped(log, events));
    let model = async {
        respond(recv(&mut requests).await, text("saved answer"));
    };
    let (reply, ()) = tokio::time::timeout(WAIT, async {
        futures::join!(
            handle.run("user".into(), "first".into(), Delivery::Queue, policy()),
            model
        )
    })
    .await
    .unwrap();
    assert_eq!(reply.unwrap().text(), "saved answer");
    drop(handle);
    let first = recorder.await.unwrap();

    let (_log, loaded) = crate::persistence::JsonlLog::open::<String>(&directory.0)
        .await
        .unwrap();
    assert_eq!(loaded.conversation.entries(), first.conversation.entries());
    assert!(matches!(
        &loaded.conversation.entries()[1].origin,
        Origin::Input { source, .. } if source == "user"
    ));
    let (builder, mut requests) = agent_builder();
    let agent = builder.resume(loaded).build().unwrap();
    let model = async move {
        let request = recv(&mut requests).await;
        assert_eq!(
            request.request.messages[2].content,
            vec![Content::text("saved answer")]
        );
        respond(request, text("resumed answer"));
    };
    let (reply, ()) = tokio::time::timeout(WAIT, async {
        futures::join!(agent.prompt("second"), model)
    })
    .await
    .unwrap();
    assert_eq!(reply.unwrap().text(), "resumed answer");
    agent.close().await.unwrap();
}

/// After a crash, a call the log never saw start (waiting for approval, or
/// behind another call) had no effect: resuming settles it as not run. A call
/// that may have started needs explicit recovery.
#[tokio::test]
async fn resuming_after_a_crash_settles_only_calls_that_never_started() {
    for started in [false, true] {
        let directory = Directory::new();
        let log =
            crate::persistence::JsonlLog::create(&directory.0, &Conversation::<String>::new(), 0)
                .await
                .unwrap();
        let pending = tool_call("echo", json!({"text": "hi"}));
        let entries = [
            Entry {
                message: Message::user("echo hi"),
                origin: Origin::Input {
                    id: InputId::new(),
                    source: "user".to_owned(),
                },
            },
            Entry {
                message: calls(vec![pending.clone()]),
                origin: Origin::Model {
                    revision: DefinitionRevision(0),
                },
            },
        ];
        let mut events: Vec<EventKind<BasicHost>> = entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| EventKind::MessageCommitted { index, entry })
            .collect();
        if started {
            events.push(EventKind::ToolStarted {
                call: pending.clone(),
                tool: "echo".into(),
            });
        }
        for (sequence, kind) in events.into_iter().enumerate() {
            let event = AgentEvent::<BasicHost> {
                sequence: sequence as u64,
                run: None,
                kind,
            };
            log.record(&event).unwrap();
        }
        log.finish().await.unwrap();

        let (log, loaded) = crate::persistence::JsonlLog::open::<String>(&directory.0)
            .await
            .unwrap();
        log.finish().await.unwrap();
        let (builder, mut requests) = agent_builder();
        let built = builder.resume(loaded).build();
        if started {
            assert!(built.is_err());
            continue;
        }
        let mut agent = built.unwrap();
        // The settled result is reported like any other entry, first.
        let first = tokio::time::timeout(WAIT, agent.events().next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            first.kind,
            EventKind::MessageCommitted { index: 2, .. }
        ));
        let model = async move {
            let request = recv(&mut requests).await;
            assert_eq!(error_kind(&request.request.messages[2]), "cancelled");
            respond(request, text("ok"));
        };
        let (reply, ()) =
            tokio::time::timeout(WAIT, async { futures::join!(agent.prompt("again"), model) })
                .await
                .unwrap();
        assert_eq!(reply.unwrap().text(), "ok");
        agent.close().await.unwrap();
    }
}
