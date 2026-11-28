//! The typing chip on the top-bar avatars.

use std::time::Duration;

use super::*;
use crate::thread::typing::{TYPING_FADE, TYPING_HOLD};

/// The chip is in the frame on the remote edit, stays through the hold, and
/// leaves after the fade. The local user never gets one.
#[gpui::test]
fn the_typing_chip_follows_a_remote_edit(cx: &mut gpui::TestAppContext) {
    let (cowork, _runtime, cx) = composer_test_cowork(cx);
    let ada = ParticipantId::new();
    cx.update(|_, cx| {
        cowork.update(cx, |cowork, cx| {
            let host = cowork.local_participant_id;
            let thread = cx.new(|cx| {
                let mut thread = test_thread(Uuid::new_v4(), Vec::new(), ThreadDraft::new(host));
                thread.apply_for_test(joined(host), cx);
                thread.apply_for_test(joined(ada), cx);
                thread
            });
            cowork
                .thread_store
                .update(cx, |store, cx| store.push_front_active(thread.clone(), cx));
            thread.update(cx, |thread, cx| {
                thread.note_remote_edit(host, cx);
                assert!(thread.typing_chip(host).is_none());
                thread.note_remote_edit(ada, cx);
            });
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("typing-chip").is_some(),
        "the chip is painted on the frame of the edit"
    );

    cx.executor().advance_clock(TYPING_HOLD);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("typing-chip").is_some());

    cx.executor()
        .advance_clock(TYPING_FADE + Duration::from_millis(1));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("typing-chip").is_none());
}

/// A keystroke on the collaborator shows on the host and not on themselves.
#[gpui::test]
fn a_collaborators_keystroke_marks_only_them_typing(cx: &mut gpui::TestAppContext) {
    let mut session = Collaboration::start(cx);
    let collaborator_thread = session.collaborator_thread().expect("joined");
    let collaborator_id =
        collaborator_thread.read_with(session.cx, |thread, _| thread.participant_id());
    let host_thread = session.host_thread.clone();
    let collaborator = session.collaborator.clone();
    session.focus(&collaborator);
    session.cx.simulate_input("!");
    session.wait_until("the host sees the collaborator typing", |this| {
        host_thread.read_with(this.cx, |thread, _| thread.typing_front(collaborator_id))
    });

    let mirror = session.collaborator_thread().expect("joined");
    assert!(mirror.read_with(session.cx, |thread, _| {
        thread.typing_chip(collaborator_id).is_none()
    }));
    let host_id = host_thread.read_with(session.cx, |thread, _| thread.participant_id());
    assert!(host_thread.read_with(session.cx, |thread, _| {
        thread.typing_chip(host_id).is_none()
    }));
}
