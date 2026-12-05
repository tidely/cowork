//! A finished run's file edit and file write, with their diffs open.

use gpui::AppContext as _;
use uuid::Uuid;

use super::SceneContext;
use crate::{
    participant::ParticipantId,
    protocol::RunOutcome,
    test_support::{ScriptedHost, streamed_text, streamed_tool_call},
    tests::test_thread,
    thread::ThreadStore,
    thread_draft::ThreadDraft,
};

const GREETING: &str = "pub struct Greeting {\n    name: String,\n}\n\nimpl Greeting {\n    pub fn new(name: &str) -> Self {\n        Self { name: name.to_owned() }\n    }\n}\n";

pub(super) fn scene(context: &SceneContext) -> anyhow::Result<()> {
    let chat = Uuid::new_v4();
    let run = Uuid::new_v4();
    let mut host = ScriptedHost::default();
    let mut events = host.start(run, "Add an excited flag to Greeting");
    events.extend(host.turn(
        run,
        [streamed_tool_call(
            "edit",
            sandbox::EditFile::NAME,
            serde_json::json!({
                "path": "greeting/src/greeting.rs",
                "old_string": "    name: String,\n}",
                "new_string": "    name: String,\n    excited: bool,\n}",
            }),
        )],
        100,
    ));
    events.extend(host.results(run, "Edited"));
    events.extend(host.turn(
        run,
        [streamed_tool_call(
            "write",
            sandbox::WriteFile::NAME,
            serde_json::json!({"path": "greeting/src/lib.rs", "content": GREETING}),
        )],
        200,
    ));
    events.extend(host.results(run, "Written"));
    events.extend(host.turn(
        run,
        [streamed_text(
            "reply",
            "Greeting now has an `excited` flag.",
            false,
        )],
        300,
    ));
    events.push(host.ended(run, RunOutcome::Completed));

    let mut stage = context.open(|_, cx| {
        let thread = cx.new(|cx| {
            let mut thread = test_thread(chat, Vec::new(), ThreadDraft::new(ParticipantId::new()));
            for event in events {
                thread.apply_for_test(event, cx);
            }
            let message = thread
                .agent_message_mut(run.into_bytes())
                .expect("the run's message");
            message.ui.work_expanded = true;
            thread
        });
        let store = cx.new(|cx| ThreadStore::with_recents([thread], cx));
        (store, Some(chat))
    })?;
    stage.capture("1-diffs")?;
    Ok(())
}
