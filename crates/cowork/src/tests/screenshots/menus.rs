//! The sidebar's and composer's menus, with their destructive items, and the
//! dialogs they lead to.

use std::{path::PathBuf, time::Duration};

use gpui::{AppContext as _, MouseButton, point, px};
use gpui_component::WindowExt as _;
use uuid::Uuid;

use super::SceneContext;
use crate::{tests::test_thread, thread::ThreadStore, thread_draft::ThreadDraft};

pub(super) fn scene(context: &SceneContext) -> anyhow::Result<()> {
    let chat = Uuid::new_v4();
    let mut stage = context.open(|_, cx| {
        let thread = cx.new(|_| {
            test_thread(
                chat,
                Vec::new(),
                ThreadDraft::new(crate::participant::ParticipantId::new()),
            )
        });
        let store = cx.new(|cx| ThreadStore::with_recents([thread], cx));
        (store, None)
    })?;
    stage.update(|cowork, _, cx| {
        assert!(cowork.create_project("Site", vec![PathBuf::from("/src/site")], cx));
        let project = cowork.projects.records()[0].id;
        let thread = cowork
            .thread_store
            .read(cx)
            .loaded(chat, cx)
            .expect("the chat");
        thread.update(cx, |thread, _| thread.set_project(Some(project)));
        cowork.add_project_folders(
            None,
            vec![PathBuf::from("/src/zed"), PathBuf::from("/src/cowork")],
            cx,
        );
        cx.notify();
    })?;
    stage.capture("1-base")?;

    let away = point(px(760.), px(400.));
    stage.click(point(px(56.), px(280.)), MouseButton::Right)?;
    stage.capture("2-chat-context-menu")?;
    stage.click(away, MouseButton::Left)?;

    stage.click(point(px(338.), px(742.)), MouseButton::Left)?;
    stage.capture("3-folder-menu")?;
    // Over the destructive item, for its hover highlight.
    stage.hover(point(px(380.), px(700.)))?;
    stage.capture("3b-folder-menu-hover")?;
    stage.click(away, MouseButton::Left)?;

    stage.hover(point(px(120.), px(252.)))?;
    stage.capture("4-project-row-hover")?;
    stage.click(point(px(253.), px(252.)), MouseButton::Left)?;
    stage.capture("5-project-menu")?;
    stage.click(away, MouseButton::Left)?;

    stage.update(|cowork, window, cx| cowork.open_create_project_dialog(window, cx))?;
    settle_entrance(&mut stage)?;
    stage.capture("6-create-project-dialog")?;
    stage.update(|_, window, cx| window.close_all_dialogs(cx))?;

    stage.update(|_, window, cx| {
        crate::archive::confirm_destructive(
            "Archive “Test”?",
            "Archiving stops sharing with 1 person. You can restore the chat from the archive.",
            "Archive",
            window,
            cx,
            |_, _| {},
        )
    })?;
    settle_entrance(&mut stage)?;
    stage.capture("7-confirm-dialog")?;
    Ok(())
}

/// Lets a dialog's entrance animation, which starts on the first frame it is
/// drawn, run to its end.
fn settle_entrance(stage: &mut super::Stage) -> anyhow::Result<()> {
    stage.draw()?;
    stage.advance(Duration::from_millis(500));
    stage.draw()
}
