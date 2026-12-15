//! Linux-only live profile with a real window and GPUI's production scheduler.
//! Run isolated with `timeout 120s cargo test --release -p cowork generation_profile
//! -- --ignored --nocapture --test-threads=1`. The ignored test itself is opt-in.
//! OLLAMA_API_BASE_URL selects the server (e.g. http://localhost:11435); model is
//! qwen3.8:27b, run by an `agent` session. No downloads, tools,
//! normal Cowork startup, statistics or persistence.
//! COWORK_GENERATION_PROFILE_{HISTORY,VARIANT,REASONING,NUM_PREDICT} accept respectively
//! 0/100/1000, short/markdown-long, true/false, 1..=256; defaults 1000,short,false,128.
//! Context 4096; producer timeout 60s, GPUI watchdog 90s, cap 2048 run events.
//! Optional COWORK_GENERATION_PROFILE_CONTROL names an existing Linux perf FIFO;
//! its reader MUST be running (`-D -1 --control=fifo:target/control`); open waits.
//! Enable follows a GPUI 500ms warmup timer, before AgentStarted/model spawn.
//! Disable follows AgentEnded and a 200ms settle timer, before checks/quit.
//! These timers allow real parser tasks/frames to run, not a guaranteed parse fence.
//! No headless Test mode, manual draw/drain, polling, batching, or forced cadence.
//! Every event follows emit_for_test (direct Thread::emit delegate) + thread_updated.
//! Counts are stage renders, NOT GPU-presented frames. Inclusive phase totals and
//! event-processing wall durations are diagnostics; model latency is separate.
//! Profiling includes the real renderer, async parsing and instrumentation overhead.
//! Window close, watchdog, failure and unwind cancel the producer/disable profiling.

#![cfg(target_os = "linux")]

use super::timeline_bench::{BenchRoot, LONG, SHORT, timeline};
use super::{test_cowork, test_thread};
use crate::{
    Cowork,
    assets::Assets,
    participant::ParticipantId,
    protocol::{HostMessage, Preview, PreviewDelta, RunEvent, RunOutcome},
    thread::{Thread, ThreadStore},
    thread_draft::ThreadDraft,
    timeline::{AgentStep, TimelineMessage},
    transcript::{RunSource, shared_entry, validate_agent_runs},
};
use agent::{
    Agent, AgentDefinition, Entry, EventKind, Origin,
    model::{Content, ContentDelta, JsonObject, LanguageModel, Message, Reasoning, Thinking},
};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    App, AppContext, Application, Bounds, Entity, Subscription, WindowBounds, WindowOptions, px,
    size,
};
use gpui_component::Root;
use std::{
    cell::RefCell,
    env,
    fs::{File, OpenOptions},
    io::{self, Write as _},
    panic::AssertUnwindSafe,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::mpsc;
use uuid::Uuid;

const PROMPT: &str = "Explain presentation batching in a short Markdown paragraph and three bullets. Do not call tools.";
const EVENT_CAP: usize = 2048;

fn setting<T: std::str::FromStr>(key: &str, default: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    env::var(format!("COWORK_GENERATION_PROFILE_{key}"))
        .unwrap_or_else(|_| default.into())
        .parse()
        .expect(key)
}
fn marker(message: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "# profile region {message}")?;
    stdout.flush()
}
struct ProfileRegion {
    control: Option<File>,
    active: bool,
}
impl ProfileRegion {
    fn begin() -> io::Result<Self> {
        let control = env::var_os("COWORK_GENERATION_PROFILE_CONTROL")
            .map(|path| {
                use std::os::unix::fs::FileTypeExt as _;
                if !std::fs::metadata(&path)?.file_type().is_fifo() {
                    return Err(io::Error::other("perf control must be an existing FIFO"));
                }
                OpenOptions::new().write(true).open(path)
            })
            .transpose()?;
        let mut region = Self {
            control,
            active: true,
        };
        if let Some(file) = &mut region.control {
            file.write_all(b"enable\n")?;
        }
        marker("begin")?;
        Ok(region)
    }
    fn finish(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.control {
            file.write_all(b"disable\n")?;
        }
        self.active = false;
        marker("end")
    }
}
impl Drop for ProfileRegion {
    fn drop(&mut self) {
        if self.active {
            if let Some(file) = &mut self.control {
                let _ = file.write_all(b"disable\n");
            }
            let _ = marker("end (early exit/unwind)");
        }
    }
}
struct Control {
    outcome: Rc<RefCell<Result<(), String>>>,
    finished: bool,
    region: Option<ProfileRegion>,
    abort: Option<tokio::task::AbortHandle>,
}
impl Control {
    fn stop(&mut self, mut result: Result<(), String>) {
        if self.finished {
            return;
        }
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
        if let Some(mut region) = self.region.take()
            && let Err(error) = region.finish()
        {
            result = Err(format!("{result:?}; perf disable: {error:?}"));
        }
        if let Err(error) = &result {
            eprintln!("generation_profile: {error:?}");
        }
        *self.outcome.borrow_mut() = result;
        self.finished = true;
    }
}
struct RunGuard {
    control: Rc<RefCell<Control>>,
    runtime: Option<tokio::runtime::Runtime>,
}
impl Drop for RunGuard {
    fn drop(&mut self) {
        self.control
            .borrow_mut()
            .stop(Err("application exited early or test unwound".into()));
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_millis(100));
        }
    }
}
#[derive(Debug, Default)]
struct Stats {
    events: usize,
    host_events: usize,
    ingest: Duration,
    lag_max: Duration,
}
struct Fixture {
    bench: Entity<BenchRoot>,
    cowork: Entity<Cowork>,
    thread: Entity<Thread>,
    thread_id: Uuid,
    message_id: Uuid,
    _stage_updates: Subscription,
}
impl Fixture {
    fn open(
        cx: &mut App,
        runtime: tokio::runtime::Handle,
        history: usize,
        response: &'static str,
    ) -> gpui::Task<anyhow::Result<Self>> {
        let thread_id = Uuid::new_v4();
        let (sender, receiver) = futures::channel::oneshot::channel();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1200.), px(760.)),
                cx,
            ))),
            ..Default::default()
        };
        let opening = cx.open_window(options, move |window, cx| {
            let messages = timeline(history, response, cx);
            let thread = cx
                .new(|_| test_thread(thread_id, messages, ThreadDraft::new(ParticipantId::new())));
            let store = cx.new(|cx| ThreadStore::with_recents([thread.clone()], cx));
            let cowork = cx.new(|cx| test_cowork(store, Some(thread_id), runtime, window, cx));
            cowork.update(cx, |cowork, _| {
                cowork.sidebar_open = false;
                cowork.follow_generation = true;
            });
            let bench = cx.new(|_| BenchRoot::stage(cowork.clone()));
            // Forward Cowork's normal notify to the harness wrapper, not a draw request.
            let subscription =
                bench.update(cx, |_, cx| cx.observe(&cowork, |_, _, cx| cx.notify()));
            let root = cx.new(|cx| Root::new(bench.clone(), window, cx));
            let _ = sender.send(Self {
                bench,
                cowork,
                thread,
                thread_id,
                message_id: Uuid::new_v4(),
                _stage_updates: subscription,
            });
            root
        });
        cx.spawn(async move |cx| {
            opening.await?;
            let fixture = receiver.await?;
            cx.update(|cx| cx.activate(true));
            Ok(fixture)
        })
    }
    fn emit(&self, event: HostMessage, stats: &mut Stats, cx: &mut App) {
        let start = Instant::now();
        self.thread
            .update(cx, |thread, cx| thread.emit_for_test(event, cx));
        self.cowork
            .update(cx, |cowork, cx| cowork.thread_updated(self.thread_id, cx));
        stats.ingest += start.elapsed();
        stats.host_events += 1;
    }
    fn check(&self, reply: &Message, cx: &App) -> anyhow::Result<()> {
        let thread = self.thread.read(cx);
        anyhow::ensure!(
            thread
                .transcript
                .entries()
                .last()
                .map(|entry| &entry.message)
                == Some(reply),
            "production transcript differs from the agent's reply"
        );
        let timeline = &thread.timeline;
        let Some(TimelineMessage::Agent(message)) = timeline.last() else {
            anyhow::bail!("missing live message")
        };
        anyhow::ensure!(
            !message.is_generating() && message.record.pending_events.is_empty(),
            "unfinished run"
        );
        // Synthetic history has no transcript: validate only the real run.
        validate_agent_runs(&thread.transcript, &[&message.record.to_protocol()], false)?;
        let (mut answer, mut reasoning) = (String::new(), String::new());
        for part in &reply.content {
            match part {
                Content::Text { text } => answer.push_str(text),
                Content::Reasoning(Reasoning::Text { text }) => reasoning.push_str(text),
                Content::ToolCall(_) => anyhow::bail!("tool call in tool-free profile"),
                _ => {}
            }
        }
        let shown: String = message
            .ui
            .output
            .steps()
            .iter()
            .filter_map(|step| match step {
                AgentStep::Thinking(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        anyhow::ensure!(
            message.ui.output.text == answer && shown == reasoning,
            "final output differs"
        );
        anyhow::ensure!(
            self.cowork.read(cx).follow_generation,
            "bottom follow disabled"
        );
        println!(
            "# scroll_offset={:?} (follow requested, bottom not guaranteed)",
            self.cowork.read(cx).timeline_scroll_handle.offset()
        );
        Ok(())
    }
}

fn relayed(event: agent::AgentEvent<agent::BasicHost>) -> Option<RunEvent> {
    Some(match event.kind {
        EventKind::Preview { index, delta } => RunEvent::Preview(Preview {
            index: index as u32,
            delta: match delta {
                ContentDelta::Text(text) => PreviewDelta::Text(text),
                ContentDelta::Reasoning(text) => PreviewDelta::Reasoning(text),
                ContentDelta::ToolCall { .. } => return None,
            },
        }),
        EventKind::MessageCommitted { index, entry } => RunEvent::Committed {
            index: index as u64,
            entry: shared_entry(&Entry {
                message: entry.message,
                origin: match entry.origin {
                    Origin::Input { id, .. } => Origin::Input {
                        id,
                        source: RunSource::Schedule,
                    },
                    Origin::Model { revision } => Origin::Model { revision },
                    Origin::Tool => Origin::Tool,
                    Origin::Context { sections } => Origin::Context { sections },
                },
            }),
        },
        EventKind::UsageReported(usage) => RunEvent::Usage {
            tokens: crate::usage::usage_tokens(&usage),
        },
        _ => return None,
    })
}

enum Update {
    Event(Instant, Box<RunEvent>),
    Done(Box<Result<Message, String>>, Duration),
}

#[test]
#[ignore = "real-window live profile; explicitly run isolated, requires Ollama qwen3.8:27b"]
fn generation_profile() {
    let history: usize = setting("HISTORY", "1000");
    let variant: String = setting("VARIANT", "short");
    let reasoning: bool = setting("REASONING", "false");
    let num_predict: usize = setting("NUM_PREDICT", "128");
    assert!([0, 100, 1000].contains(&history));
    assert!(matches!(variant.as_str(), "short" | "markdown-long"));
    assert!((1..=256).contains(&num_predict));
    println!(
        "# real-window profile model=qwen3.8:27b history={history} variant={variant} reasoning={reasoning} num_predict={num_predict}; production GPUI scheduling"
    );
    let outcome = Rc::new(RefCell::new(Err("profile did not complete".to_owned())));
    let control = Rc::new(RefCell::new(Control {
        outcome: outcome.clone(),
        finished: false,
        region: None,
        abort: None,
    }));
    let guard = RunGuard {
        control: control.clone(),
        runtime: Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("profile runtime"),
        ),
    };
    let runtime = guard.runtime.as_ref().unwrap().handle().clone();
    // Application uses Production mode even with test-support enabled. Do not
    // substitute HeadlessAppContext: its Test effect flush eagerly draws windows.
    Application::with_platform(gpui_platform::current_platform(false)).with_assets(Assets).run(move |cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
        let closed = control.clone();
        cx.on_window_closed(move |cx, _| {
            closed.borrow_mut().stop(Err("profile window closed".into()));
            cx.quit();
        }).detach();
        let quitting = control.clone();
        cx.on_app_quit(move |_| {
            quitting.borrow_mut().stop(Err("application quit before completion".into()));
            async {}
        }).detach();
        let watchdog = control.clone();
        let deadline = cx.background_executor().timer(Duration::from_secs(90));
        cx.spawn(async move |cx| {
            deadline.await;
            if !watchdog.borrow().finished {
                watchdog.borrow_mut().stop(Err("GPUI watchdog timeout (90s)".into()));
                cx.update(|cx| cx.quit());
            }
        }).detach();
        let response = if variant == "short" { SHORT } else { LONG };
        let opening = Fixture::open(cx, runtime.clone(), history, response);
        cx.spawn(async move |cx| {
            let run = AssertUnwindSafe(async {
                let fixture = opening.await?;
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if control.borrow().finished { return Ok::<_, anyhow::Error>(()); }
                let (draws_before, phases_before) = cx.update(|cx| {
                    let stage = fixture.bench.read(cx);
                    (stage.draws(), stage.profile_phases())
                });
                control.borrow_mut().region = Some(ProfileRegion::begin()?);
                let region_started = Instant::now();
                let mut stats = Stats::default();
                cx.update(|cx| fixture.emit(HostMessage::AgentStarted {
                    id: fixture.message_id.into_bytes(), comment_group_id: None,
                    started_at: SystemTime::now(), model: None,
                }, &mut stats, cx));
                let (sender, mut receiver) = mpsc::unbounded_channel();
                let queued = Arc::new(AtomicUsize::new(0));
                let queued_max = Arc::new(AtomicUsize::new(0));
                let producer_queued = queued.clone();
                let producer_max = queued_max.clone();
                let task = runtime.spawn(async move {
                    let started = Instant::now();
                    let result = async {
                        let base = env::var("OLLAMA_API_BASE_URL")
                            .unwrap_or_else(|_| "http://localhost:11434".into());
                        let mut options = JsonObject::new();
                        options.insert(
                            "options".into(),
                            serde_json::json!({"num_ctx": 4096, "num_predict": num_predict}),
                        );
                        let definition = AgentDefinition {
                            thinking: Some(if reasoning { Thinking::Enabled } else { Thinking::Disabled }),
                            options,
                            ..AgentDefinition::new(LanguageModel::new("qwen3.8:27b"))
                        };
                        let count = Arc::new(AtomicUsize::new(0));
                        let sender = sender.clone();
                        let (handle, mut events) = Agent::builder(agent::Ollama::new(&base)?, definition)
                            .without_dynamic_tools()
                            .sampling(agent::Sampling { max_output_tokens: None, ..Default::default() })
                            .spawn()?;
                        let relay = tokio::spawn(async move {
                            while let Some(event) = events.next().await {
                                let Some(event) = relayed(event) else { continue };
                                if count.fetch_add(1, Ordering::SeqCst) >= EVENT_CAP { continue; }
                                let pending = producer_queued.fetch_add(1, Ordering::SeqCst) + 1;
                                producer_max.fetch_max(pending, Ordering::SeqCst);
                                let _ = sender.send(Update::Event(Instant::now(), Box::new(event)));
                            }
                        });
                        let policy = agent::Policy {
                            access: agent::QueueAccess::Protected,
                            fallback: agent::Fallback::Queue,
                            lifetime: agent::Lifetime::Retain,
                        };
                        let prompt = handle.run("user".into(), PROMPT.into(), agent::Delivery::Queue, policy);
                        let reply = tokio::time::timeout(Duration::from_secs(60), prompt)
                            .await
                            .map_err(|_| anyhow::anyhow!("producer timeout (60s)"))??;
                        // Closing the only handle stops the idle session, which ends the stream.
                        drop(handle);
                        relay.await?;
                        Ok::<_, anyhow::Error>(reply.message)
                    }.await;
                    let _ = sender.send(Update::Done(
                        Box::new(result.map_err(|e| format!("{e:#}"))),
                        started.elapsed(),
                    ));
                });
                control.borrow_mut().abort = Some(task.abort_handle());
                // Same serial recv/update flow as production. No arbitrary poll
                // bursts or presentation batching; parser tasks and frames run normally.
                let mut events = Vec::new();
                let (result, model_wall) = loop {
                    let update = receiver.recv().await.ok_or_else(|| anyhow::anyhow!("producer exited without completion"))?;
                    if control.borrow().finished { return Ok(()); }
                    match update {
                        Update::Event(arrived, event) => {
                            queued.fetch_sub(1, Ordering::SeqCst);
                            stats.lag_max = stats.lag_max.max(arrived.elapsed());
                            anyhow::ensure!(events.len() < EVENT_CAP, "event cap exceeded");
                            events.push((*event).clone());
                            cx.update(|cx| fixture.emit(HostMessage::AgentEvent { id: fixture.message_id.into_bytes(), event: *event }, &mut stats, cx));
                            stats.events += 1;
                        }
                        Update::Done(result, wall) => break (*result, wall),
                    }
                };
                let outcome = match &result { Ok(_) => RunOutcome::Completed, Err(error) => RunOutcome::Failed(error.clone()) };
                cx.update(|cx| fixture.emit(HostMessage::AgentEnded { id: fixture.message_id.into_bytes(), outcome, duration: model_wall }, &mut stats, cx));
                cx.background_executor().timer(Duration::from_millis(200)).await;
                if control.borrow().finished { return Ok(()); }
                // Disable before correctness folding, reporting and runtime shutdown.
                let region_wall = region_started.elapsed();
                if let Some(mut region) = control.borrow_mut().region.take() { region.finish()?; }
                cx.update(|cx| {
                    let stage = fixture.bench.read(cx);
                    let renders = stage.draws() - draws_before;
                    let after = stage.profile_phases();
                    let phases: [Duration; 3] = std::array::from_fn(|i| after.durations[i] - phases_before.durations[i]);
                    let calls: [usize; 3] = std::array::from_fn(|i| after.calls[i] - phases_before.calls[i]);
                    println!("# event processing (wall totals, excludes scheduled frames): {stats:#?}");
                    println!("# stage_renders={renders} editor_layout/prepaint/paint_totals={phases:?} phase_calls={calls:?}");
                    println!("# queued_events_max={} model_wall={model_wall:?} region_wall={:?} (model/network latency is not CPU cost)", queued_max.load(Ordering::SeqCst), region_wall);
                    anyhow::ensure!(renders > 0 && calls.iter().all(|&n| n > 0), "no actual stage renders");
                    anyhow::ensure!(queued.load(Ordering::SeqCst) == 0 && stats.events == events.len() && stats.host_events == events.len() + 2, "event counts differ");
                    let reply = result.map_err(anyhow::Error::msg)?;
                    anyhow::ensure!(!events.is_empty(), "empty generation");
                    fixture.check(&reply, cx)
                })
            }).catch_unwind().await;
            let result = match run {
                Ok(result) => result.map_err(|error| format!("{error:#}")),
                Err(panic) => Err(format!("GPUI profile task panicked: {}", panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("non-string panic"))),
            };
            if !control.borrow().finished {
                control.borrow_mut().stop(result);
                cx.update(|cx| cx.quit());
            }
        }).detach();
    });
    drop(guard);
    let result = outcome.borrow().clone();
    assert!(result.is_ok(), "generation_profile failed: {result:?}");
}
