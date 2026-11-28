//! Who is typing in the shared draft, derived from remote CRDT edits.
//!
//! Each peer has at most one timer. A further edit replaces it, so the badge
//! stays up through continuous typing and drops one hold after the last edit.
//! The view reads this; it does not keep its own clocks.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{Context, Task};

use super::Thread;
use crate::participant::ParticipantId;

/// How long the badge stays fully shown after the latest remote edit.
pub(crate) const TYPING_HOLD: Duration = Duration::from_secs(3);
/// The chip fades out over this once the hold ends, then leaves the tree.
pub(crate) const TYPING_FADE: Duration = Duration::from_millis(120);
/// Avatars slide back to join order over this once typing stops.
pub(crate) const STACK_SLIDE: Duration = Duration::from_millis(150);

/// Avatars drawn in the top bar before the rest collapse into "+N".
pub(crate) const VISIBLE_PARTICIPANTS: usize = 5;

/// Where one avatar is sliding, in slot units (one step is one overlap).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SlotMotion {
    pub from: f32,
    pub to: f32,
    pub generation: u64,
    /// Still inside [`STACK_SLIDE`]. Afterwards the avatar paints in stack order.
    pub sliding: bool,
}

/// The chip while it is in the tree, including the fade out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TypingChip {
    pub fading: bool,
    /// Bumped when the fade direction changes, so the animation restarts.
    pub epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Showing,
    Fading,
}

struct PeerTyping {
    /// The edit that last armed the hold. The timer hides the badge; tests read
    /// this to check that a later edit replaces the earlier one.
    #[cfg_attr(not(test), allow(dead_code))]
    edited_at: Instant,
    phase: Phase,
    /// Identifies the hold task. A replaced edit bumps it so the old timer is ignored.
    generation: u64,
    fade_epoch: u64,
    task: Task<()>,
}

struct SlotShift {
    from: f32,
    to: f32,
    started: Instant,
    generation: u64,
}

#[derive(Default)]
pub(super) struct TypingState {
    peers: HashMap<ParticipantId, PeerTyping>,
    /// Set when a draft update names its author. The caller that can spawn arms the timer.
    observed: Option<ParticipantId>,
    /// Visible order the stack last moved toward.
    stack_target: Vec<ParticipantId>,
    slots: HashMap<ParticipantId, SlotShift>,
}

impl Thread {
    /// A remote edit just landed. Local edits and read-only peers never arm a badge.
    pub(crate) fn note_remote_edit(&mut self, author: ParticipantId, cx: &mut Context<Self>) {
        if !self.shows_typing_for(author) {
            return;
        }
        let now = cx.background_executor().now();
        let previous = self.typing.peers.get(&author);
        let already_showing = previous.is_some_and(|peer| peer.phase == Phase::Showing);
        let generation = previous
            .map(|peer| peer.generation.wrapping_add(1))
            .unwrap_or(1);
        // A continued hold keeps the chip's fade identity so it does not blink.
        let fade_epoch = match previous {
            Some(peer) if peer.phase == Phase::Showing => peer.fade_epoch,
            Some(peer) => peer.fade_epoch.wrapping_add(1),
            None => 1,
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_HOLD).await;
            _ = this.update(cx, |this, cx| {
                this.begin_fade(author, generation, cx);
            });
        });
        self.typing.peers.insert(
            author,
            PeerTyping {
                edited_at: now,
                phase: Phase::Showing,
                generation,
                fade_epoch,
                task,
            },
        );
        if !already_showing {
            self.refresh_stack();
            cx.notify();
        }
    }

    /// Arms a badge for the author recorded by the draft update just applied.
    pub(crate) fn note_observed_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(author) = self.typing.observed.take() {
            self.note_remote_edit(author, cx);
        }
    }

    /// When this peer's latest remote edit was applied, on the executor clock.
    #[cfg(test)]
    pub(crate) fn last_remote_edit(&self, participant: ParticipantId) -> Option<Instant> {
        self.typing
            .peers
            .get(&participant)
            .map(|peer| peer.edited_at)
    }

    pub(crate) fn typing_chip(&self, participant: ParticipantId) -> Option<TypingChip> {
        self.typing.peers.get(&participant).map(|peer| TypingChip {
            fading: peer.phase == Phase::Fading,
            epoch: peer.fade_epoch,
        })
    }

    /// Typists still in the hold sit at the front of the stack. A fade has started the return.
    pub(crate) fn typing_front(&self, participant: ParticipantId) -> bool {
        self.typing
            .peers
            .get(&participant)
            .is_some_and(|peer| peer.phase == Phase::Showing)
    }

    pub(crate) fn slot_motion(
        &self,
        participant: ParticipantId,
        now: Instant,
    ) -> Option<SlotMotion> {
        let shift = self.typing.slots.get(&participant)?;
        let sliding = (shift.to - shift.from).abs() > 0.01
            && now.saturating_duration_since(shift.started) < STACK_SLIDE;
        Some(SlotMotion {
            from: shift.from,
            to: shift.to,
            generation: shift.generation,
            sliding,
        })
    }

    pub(super) fn observe_remote_author(&mut self, author: Option<ParticipantId>) {
        self.typing.observed = author;
    }

    pub(super) fn clear_observed_author(&mut self) {
        self.typing.observed = None;
    }

    /// Drops a badge that a departure or a lost edit permission made impossible.
    pub(super) fn clear_participant_typing(&mut self, participant: ParticipantId) {
        if self.typing.peers.remove(&participant).is_some() {
            self.refresh_stack();
        }
    }

    /// Readers cannot type. Hide a badge that outlived the permission.
    pub(super) fn clear_readonly_typing(&mut self) {
        let stale = self
            .typing
            .peers
            .keys()
            .copied()
            .filter(|participant| !self.shows_typing_for(*participant))
            .collect::<Vec<_>>();
        if stale.is_empty() {
            return;
        }
        for participant in stale {
            self.typing.peers.remove(&participant);
        }
        self.refresh_stack();
    }

    pub(super) fn refresh_participant_stack(&mut self) {
        self.refresh_stack();
    }

    fn shows_typing_for(&self, author: ParticipantId) -> bool {
        if author == self.participant_id {
            return false;
        }
        // The host is not subject to the peer mode table.
        if self.host_id() == Some(author) {
            return true;
        }
        self.participants.contains(&author)
            && self.peer_permissions.mode_for(author).can_edit_draft()
    }

    fn begin_fade(&mut self, author: ParticipantId, generation: u64, cx: &mut Context<Self>) {
        let Some(peer) = self.typing.peers.get(&author) else {
            return;
        };
        if peer.generation != generation || peer.phase != Phase::Showing {
            return;
        }
        let fade_epoch = peer.fade_epoch.wrapping_add(1);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_FADE).await;
            _ = this.update(cx, |this, cx| {
                this.finish_fade(author, generation, cx);
            });
        });
        let Some(peer) = self.typing.peers.get_mut(&author) else {
            return;
        };
        peer.phase = Phase::Fading;
        peer.fade_epoch = fade_epoch;
        peer.task = task;
        self.refresh_stack();
        cx.notify();
    }

    fn finish_fade(&mut self, author: ParticipantId, generation: u64, cx: &mut Context<Self>) {
        let Some(peer) = self.typing.peers.get(&author) else {
            return;
        };
        if peer.generation != generation || peer.phase != Phase::Fading {
            return;
        }
        self.typing.peers.remove(&author);
        self.refresh_stack();
        cx.notify();
    }

    fn refresh_stack(&mut self) {
        let next = participant_stack(self.participants(), |participant| {
            self.typing_front(participant)
        })
        .0;
        if next == self.typing.stack_target {
            return;
        }
        // The same clock `with_animation` reads outside tests. Slot sampling
        // only has to agree with that animation in the running app.
        let now = Instant::now();
        let previous_slots = std::mem::take(&mut self.typing.slots);
        let previous_target = std::mem::take(&mut self.typing.stack_target);
        let mut slots = HashMap::with_capacity(next.len());
        let generation = previous_slots
            .values()
            .next()
            .map(|shift| shift.generation.wrapping_add(1))
            .unwrap_or(1);
        for (index, participant) in next.iter().copied().enumerate() {
            let to = index as f32;
            let from =
                position_at(&previous_slots, &previous_target, participant, now).unwrap_or(to);
            slots.insert(
                participant,
                SlotShift {
                    from,
                    to,
                    started: now,
                    generation,
                },
            );
        }
        self.typing.slots = slots;
        self.typing.stack_target = next;
    }
}

fn position_at(
    slots: &HashMap<ParticipantId, SlotShift>,
    target: &[ParticipantId],
    participant: ParticipantId,
    now: Instant,
) -> Option<f32> {
    if let Some(shift) = slots.get(&participant) {
        let t = slide_progress(now.saturating_duration_since(shift.started));
        return Some(shift.from + (shift.to - shift.from) * t);
    }
    target
        .iter()
        .position(|id| *id == participant)
        .map(|index| index as f32)
}

fn slide_progress(elapsed: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / STACK_SLIDE.as_secs_f32()).clamp(0., 1.);
    // Matches `gpui::ease_out_quint`, so an interrupt samples the position on screen.
    1. - (1. - t).powi(5)
}

/// Visible avatars, typists at the front (the rightmost, painted last), each
/// group in join order. A typist past the first [`VISIBLE_PARTICIPANTS`] takes
/// a slot from the latest visible person who is not typing.
pub(crate) fn participant_stack(
    participants: &[ParticipantId],
    typing: impl Fn(ParticipantId) -> bool,
) -> (Vec<ParticipantId>, usize) {
    let limit = participants.len().min(VISIBLE_PARTICIPANTS);
    let mut visible: Vec<ParticipantId> = participants.iter().copied().take(limit).collect();
    let promoted = participants
        .iter()
        .copied()
        .skip(limit)
        .filter(|participant| typing(*participant))
        .collect::<Vec<_>>();
    let room = visible
        .iter()
        .filter(|participant| !typing(**participant))
        .count();
    let take = promoted.len().min(room);
    let mut removed = 0;
    while removed < take {
        let Some(index) = visible
            .iter()
            .rposition(|participant| !typing(*participant))
        else {
            break;
        };
        visible.remove(index);
        removed += 1;
    }
    visible.extend(promoted.into_iter().take(take));

    let (mut idle, mut typing_ids) = (Vec::new(), Vec::new());
    for participant in visible {
        if typing(participant) {
            typing_ids.push(participant);
        } else {
            idle.push(participant);
        }
    }
    idle.append(&mut typing_ids);
    let hidden = participants.len() - idle.len();
    (idle, hidden)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::AppContext as _;

    use super::*;
    use crate::{
        protocol,
        thread::{PeerMode, Thread, draft::ThreadDraft},
    };

    fn ids(n: usize) -> Vec<ParticipantId> {
        (1..=n)
            .map(|index| ParticipantId::from_uuid(uuid::Uuid::from_u128(index as u128)))
            .collect()
    }

    fn joined(participant: ParticipantId) -> protocol::HostMessage {
        protocol::HostMessage::ParticipantJoined {
            participant: participant.into_bytes(),
            profile: protocol::Profile::default(),
        }
    }

    fn hosted(cx: &mut gpui::App) -> (gpui::Entity<Thread>, ParticipantId, ParticipantId) {
        let host = ParticipantId::new();
        let peer = ParticipantId::new();
        let thread = cx.new(|cx| {
            let mut thread = Thread::new_local(
                "Test".into(),
                Vec::new(),
                ThreadDraft::new(host),
                host,
                Arc::default(),
                None,
            );
            thread.apply_for_test(joined(host), cx);
            thread.apply_for_test(joined(peer), cx);
            thread
        });
        (thread, host, peer)
    }

    fn drain(cx: &mut gpui::TestAppContext) {
        while cx.background_executor.tick() {}
    }

    /// Typists move to the front, keeping join order, and a hidden typist
    /// takes a visible slot from someone who is not typing.
    #[test]
    fn typists_move_front_and_out_of_overflow() {
        let people = ids(7);
        let [a, b, c, d, e, f, g] = people.as_slice() else {
            unreachable!("seven participants");
        };
        let order = |typing: &[ParticipantId]| {
            participant_stack(&people, |participant| typing.contains(&participant))
        };

        assert_eq!(order(&[]), (vec![*a, *b, *c, *d, *e], 2));
        assert_eq!(order(&[*c]), (vec![*a, *b, *d, *e, *c], 2));
        // G was in the overflow. E, the latest visible non-typist, yields the slot.
        assert_eq!(order(&[*g]), (vec![*a, *b, *c, *d, *g], 2));
        assert_eq!(order(&[*c, *f]), (vec![*a, *b, *d, *c, *f], 2));
        // Every visible slot is already a typist, so later typists stay counted.
        assert_eq!(
            order(&[*a, *b, *c, *d, *e, *f, *g]),
            (vec![*a, *b, *c, *d, *e], 2)
        );
    }

    /// The badge shows on the edit, stays through further edits, and leaves
    /// one hold after the last. The local user and a read-only peer never get one.
    #[gpui::test]
    fn typing_hold_follows_the_last_remote_edit(cx: &mut gpui::TestAppContext) {
        let (thread, host, peer) = cx.update(hosted);
        let reader = ParticipantId::new();
        let first_edit = thread.update(cx, |thread, cx| {
            thread.apply_for_test(joined(reader), cx);
            thread
                .peer_permissions
                .set_override(reader, Some(PeerMode::ReadOnly));
            thread.note_remote_edit(host, cx);
            thread.note_remote_edit(reader, cx);
            assert!(thread.typing_chip(host).is_none());
            assert!(thread.typing_chip(reader).is_none());
            thread.note_remote_edit(peer, cx);
            assert_eq!(
                thread.typing_chip(peer),
                Some(TypingChip {
                    fading: false,
                    epoch: 1,
                })
            );
            assert!(thread.typing_front(peer));
            thread
                .last_remote_edit(peer)
                .expect("the edit was recorded")
        });
        drain(cx);

        cx.background_executor
            .advance_clock(TYPING_HOLD - Duration::from_secs(1));
        drain(cx);
        thread.update(cx, |thread, cx| {
            assert!(thread.typing_front(peer));
            thread.note_remote_edit(peer, cx);
            assert!(thread.last_remote_edit(peer) > Some(first_edit));
        });
        drain(cx);

        // Past the first edit's hold, still inside the hold the second edit armed.
        cx.background_executor
            .advance_clock(TYPING_HOLD - Duration::from_secs(1));
        drain(cx);
        thread.read_with(cx, |thread, _| {
            assert!(thread.typing_front(peer));
        });

        // One second of the second hold is left. Stopping on that instant
        // starts the fade without also running it: a longer jump would, because
        // the test clock fires every timer inside the jump, including the fade
        // the hold schedules.
        cx.background_executor.advance_clock(Duration::from_secs(1));
        thread.read_with(cx, |thread, _| {
            assert_eq!(
                thread.typing_chip(peer),
                Some(TypingChip {
                    fading: true,
                    epoch: 2,
                })
            );
            assert!(!thread.typing_front(peer));
        });

        cx.background_executor.advance_clock(TYPING_FADE);
        drain(cx);
        thread.read_with(cx, |thread, _| {
            assert!(thread.typing_chip(peer).is_none());
        });
    }

    /// A mirror attributes a named draft update and ignores one the host sent
    /// for bookkeeping. Applying it is what arms the badge.
    #[gpui::test]
    fn named_draft_update_arms_the_badge(cx: &mut gpui::TestAppContext) {
        let (thread, host, peer) = cx.update(hosted);
        let update = thread.read_with(cx, |thread, _| thread.draft().encode_state());
        thread.update(cx, |thread, cx| {
            thread
                .try_apply_for_test(
                    protocol::HostMessage::DraftUpdate {
                        author: None,
                        update: update.clone(),
                    },
                    cx,
                )
                .unwrap();
            thread.note_observed_edit(cx);
            assert!(thread.typing_chip(host).is_none());

            thread
                .try_apply_for_test(
                    protocol::HostMessage::DraftUpdate {
                        author: Some(peer.into_bytes()),
                        update,
                    },
                    cx,
                )
                .unwrap();
            thread.note_observed_edit(cx);
            assert!(thread.typing_front(peer));

            // The local user's own echo is not a remote edit.
            thread
                .try_apply_for_test(
                    protocol::HostMessage::DraftUpdate {
                        author: Some(host.into_bytes()),
                        update: thread.draft().encode_state(),
                    },
                    cx,
                )
                .unwrap();
            thread.note_observed_edit(cx);
            assert!(thread.typing_chip(host).is_none());
        });
    }
}
