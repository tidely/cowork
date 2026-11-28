//! The top bar: window controls, the sidebar toggle, sharing, and who is
//! in the thread.

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, IntoElement, MouseButton, SharedString,
    Window, div, ease_out_quint, point, prelude::*, px, rgb,
};
use gpui_base::GlobalState;
use gpui_component::{ActiveTheme as _, TitleBar, sidebar::SidebarToggleButton, tooltip::Tooltip};

use crate::{
    Cowork, MainStage,
    avatar_card::AvatarCardSubject,
    participant::ParticipantId,
    thread::{
        Thread,
        typing::{STACK_SLIDE, TYPING_FADE},
    },
};

/// The height of the top bar and of the bottom bars below the sidebar and
/// the main stage: the sidebar header's row height, so the window's chrome
/// is as compact as the sidebar's rows.
const BAR_HEIGHT: f32 = 36.;
pub(crate) const TOP_BAR_HEIGHT: gpui::Pixels = px(BAR_HEIGHT);

/// `SidebarToggleButton` is a small icon button (`size_6`, 24px) centered in
/// the top bar; matching its top gap on the left keeps it evenly inset from
/// the window corner.
const SIDEBAR_TOGGLE_INSET: gpui::Pixels = px((BAR_HEIGHT - 24.) / 2.);

pub(crate) fn macos_traffic_light_position() -> gpui::Point<gpui::Pixels> {
    const MACOS_TRAFFIC_LIGHT_X_INSET: gpui::Pixels = px(12.);
    const MACOS_TRAFFIC_LIGHT_SIZE: gpui::Pixels = px(14.);

    point(
        MACOS_TRAFFIC_LIGHT_X_INSET,
        (TOP_BAR_HEIGHT - MACOS_TRAFFIC_LIGHT_SIZE) / 2.,
    )
}

impl Cowork {
    fn render_sidebar_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("top-bar-sidebar-toggle")
            .debug_selector(|| "top-bar-sidebar-toggle".to_owned())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                SidebarToggleButton::new()
                    .collapsed(!self.sidebar_open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open.toggle();
                        cx.notify();
                    })),
            )
    }

    pub(crate) fn render_top_bar(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_thread = self
            .active_thread_id(cx)
            .filter(|_| self.main_stage == MainStage::Thread)
            .and_then(|thread_id| self.thread_store.read(cx).loaded(thread_id, cx));

        TitleBar::new()
            .h(TOP_BAR_HEIGHT)
            .bg(cx.theme().title_bar)
            .border_0()
            .when(!cfg!(target_os = "macos"), |this| {
                this.pl(SIDEBAR_TOGGLE_INSET)
            })
            .child(
                div()
                    .id("top-bar-content")
                    .debug_selector(|| "top-bar-content".to_owned())
                    .h_full()
                    .w_full()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                    })
                    .child(self.render_sidebar_toggle(cx))
                    .child(
                        div()
                            .h_full()
                            .mr_1p5()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .children(
                                active_thread.as_ref().and_then(|thread| {
                                    self.render_participants(thread.read(cx), cx)
                                }),
                            )
                            .when(self.main_stage == MainStage::Thread, |this| {
                                this.child(self.render_thread_menu(cx))
                            }),
                    ),
            )
    }

    /// The connected participants of a shared thread as overlapping avatars.
    /// Typists sit at the front so the chip is not covered; everyone else
    /// keeps join order.
    fn render_participants(&self, thread: &Thread, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if thread.participants().is_empty() {
            return None;
        }
        let (visible, hidden) =
            crate::thread::typing::participant_stack(thread.participants(), |participant| {
                thread.typing_front(participant)
            });
        let now = Instant::now();
        let reduce_motion = cx.reduce_motion();
        let mut avatars = visible
            .iter()
            .enumerate()
            .map(|(index, &participant)| {
                let motion = thread.slot_motion(participant, now);
                let sliding = motion.is_some_and(|motion| motion.sliding);
                (
                    sliding,
                    index,
                    self.participant_slot(thread, participant, index, motion, reduce_motion, cx),
                )
            })
            .collect::<Vec<_>>();
        // A sliding avatar paints last, so it stays visible while it moves.
        // Chips are a later pass: the next avatar in the stack would cover a
        // chip that lived inside the previous avatar.
        avatars.sort_by_key(|(sliding, index, _)| (*sliding, *index));
        let mut chips = visible
            .iter()
            .enumerate()
            .filter_map(|(index, &participant)| {
                let chip = thread.typing_chip(participant)?;
                let motion = thread.slot_motion(participant, now);
                let sliding = motion.is_some_and(|motion| motion.sliding);
                Some((
                    sliding,
                    index,
                    typing_chip_layer(participant, chip, index, motion, reduce_motion, cx),
                ))
            })
            .collect::<Vec<_>>();
        chips.sort_by_key(|(sliding, index, _)| (*sliding, *index));
        let avatars_width = AVATAR_SIZE + AVATAR_STEP * (visible.len().saturating_sub(1) as f32);

        Some(
            div()
                .id("participants")
                .debug_selector(|| "participants".to_owned())
                .flex_none()
                .flex()
                .items_center()
                .occlude()
                .child(
                    div()
                        // The last chip hangs 2px past the last circle. The box
                        // includes that so a clipping ancestor does not cut it.
                        // Overflow stays visible (GPUI's default): the 2px below
                        // the circle paints into the bar, which has room.
                        .w(px(avatars_width + CHIP_OVERHANG_X))
                        .h(px(AVATAR_SIZE))
                        .flex_none()
                        .relative()
                        .children(avatars.into_iter().map(|(_, _, avatar)| avatar))
                        .children(chips.into_iter().map(|(_, _, chip)| chip)),
                )
                .when(hidden > 0, |this| {
                    this.child(
                        div()
                            .ml_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("+{hidden}")),
                    )
                })
                .into_any_element(),
        )
    }

    fn participant_slot(
        &self,
        thread: &Thread,
        participant: ParticipantId,
        index: usize,
        motion: Option<crate::thread::typing::SlotMotion>,
        reduce_motion: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let to = motion.map(|motion| motion.to).unwrap_or(index as f32) * AVATAR_STEP;
        let from = motion.map(|motion| motion.from).unwrap_or(index as f32) * AVATAR_STEP;
        let generation = motion.map(|motion| motion.generation).unwrap_or(0);
        let sliding = motion.is_some_and(|motion| motion.sliding) && !reduce_motion;
        let avatar = self.participant_face(thread, participant, cx);
        let slot = div().absolute().top_0().size(px(AVATAR_SIZE)).child(avatar);
        if !sliding || (to - from).abs() < 0.5 {
            return slot.left(px(to)).into_any_element();
        }
        slot.with_animation(
            SharedString::from(format!(
                "participant-slot-{}-{generation}",
                participant.as_uuid()
            )),
            Animation::new(STACK_SLIDE).with_easing(ease_out_quint()),
            move |slot, delta| slot.left(px(from + (to - from) * delta)),
        )
        .into_any_element()
    }

    fn participant_face(
        &self,
        thread: &Thread,
        participant: ParticipantId,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let name = self.name_of(participant);
        let chip = thread.typing_chip(participant);
        let typing = chip.is_some();
        let label = if typing {
            format!("{name}, typing")
        } else {
            name.to_string()
        };
        let card = self.avatar_card(AvatarCardSubject::Participant(participant));
        div()
            .relative()
            .size(px(AVATAR_SIZE))
            .child(
                self.render_participant_avatar(participant, px(AVATAR_SIZE))
                    // Separates overlapping avatars from each other.
                    .border_2()
                    .border_color(cx.theme().title_bar),
            )
            .id(SharedString::from(format!(
                "participant-{}",
                participant.as_uuid()
            )))
            .aria_label(label)
            .debug_selector({
                let selector = format!("participant-{}", participant.as_uuid());
                move || selector.clone()
            })
            .when(typing, |this| {
                let name = name.clone();
                // `Window::prepaint_tooltip` anchors the tooltip to the pointer,
                // not the element, so it cannot be centered under the avatar.
                this.tooltip(move |window, cx| {
                    Tooltip::new(format!("{name} is typing")).build(window, cx)
                })
            })
            .when(!typing, |this| this.tooltip(card))
    }
}

const AVATAR_SIZE: f32 = 24.;
const AVATAR_OVERLAP: f32 = 6.;
const AVATAR_STEP: f32 = AVATAR_SIZE - AVATAR_OVERLAP;
const CHIP_WIDTH: f32 = 12.;
const CHIP_HEIGHT: f32 = 8.;
/// How far the chip hangs past the circle's bounding box. Its center then
/// sits by the bottom-right corner, with about half the pill outside the disc.
const CHIP_OVERHANG_X: f32 = 2.;
const CHIP_OVERHANG_Y: f32 = 2.;
const CHIP_FILL: u32 = 0x27272a;
const CHIP_RING: u32 = 0x18181b;
const CHIP_DOT: u32 = 0xd4d4d8;
const DOT_PERIOD: Duration = Duration::from_millis(1200);
const DOT_STAGGER: Duration = Duration::from_millis(150);

/// Top-left of the chip in the stack, for an avatar whose left edge is `slot_x`.
fn chip_origin(slot_x: f32) -> (f32, f32) {
    (
        slot_x + AVATAR_SIZE - CHIP_WIDTH + CHIP_OVERHANG_X,
        AVATAR_SIZE - CHIP_HEIGHT + CHIP_OVERHANG_Y,
    )
}

fn typing_chip_layer(
    participant: ParticipantId,
    chip: crate::thread::typing::TypingChip,
    index: usize,
    motion: Option<crate::thread::typing::SlotMotion>,
    reduce_motion: bool,
    cx: &gpui::App,
) -> AnyElement {
    // A one-shot under reduced motion jumps to its end, which would hide a
    // fade-out for the whole fade. Omit the chip instead.
    if chip.fading && reduce_motion {
        return div().into_any_element();
    }
    let slot_to = motion.map(|motion| motion.to).unwrap_or(index as f32) * AVATAR_STEP;
    let slot_from = motion.map(|motion| motion.from).unwrap_or(index as f32) * AVATAR_STEP;
    let generation = motion.map(|motion| motion.generation).unwrap_or(0);
    let sliding = motion.is_some_and(|motion| motion.sliding) && !reduce_motion;
    let (to_x, _) = chip_origin(slot_to);
    let (from_x, _) = chip_origin(slot_from);
    // The chip is positioned against this shell, which slides with the avatar.
    // Painting it after every avatar keeps the overhang above the next circle.
    let shell = div()
        .absolute()
        .top_0()
        .child(typing_chip_face(participant, chip, cx));
    if !sliding || (to_x - from_x).abs() < 0.5 {
        return shell.left(px(to_x)).into_any_element();
    }
    shell
        .with_animation(
            SharedString::from(format!(
                "typing-chip-slot-{}-{generation}",
                participant.as_uuid()
            )),
            Animation::new(STACK_SLIDE).with_easing(ease_out_quint()),
            move |shell, delta| shell.left(px(from_x + (to_x - from_x) * delta)),
        )
        .into_any_element()
}

fn typing_chip_face(
    participant: ParticipantId,
    chip: crate::thread::typing::TypingChip,
    cx: &gpui::App,
) -> AnyElement {
    let reduce_motion = cx.reduce_motion();
    let (_, top) = chip_origin(0.);
    let face = div()
        .absolute()
        .top(px(top))
        .left_0()
        .w(px(CHIP_WIDTH))
        .h(px(CHIP_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(2.))
        .rounded_full()
        .border_1()
        .border_color(rgb(CHIP_RING))
        .bg(rgb(CHIP_FILL))
        .debug_selector(|| "typing-chip".to_owned())
        .children((0..3).map(|index| typing_dot(index, reduce_motion)));
    if !chip.fading {
        return face.into_any_element();
    }
    let epoch = chip.epoch;
    face.with_animation(
        SharedString::from(format!("typing-fade-{epoch}-{}", participant.as_uuid())),
        Animation::new(TYPING_FADE),
        |face, delta| face.opacity(1. - delta),
    )
    .into_any_element()
}

fn typing_dot(index: usize, reduce_motion: bool) -> AnyElement {
    let dot = div()
        .size(px(2.))
        .flex_none()
        .rounded_full()
        .bg(rgb(CHIP_DOT));
    if reduce_motion {
        return dot.into_any_element();
    }
    let offset = index as f32 * (DOT_STAGGER.as_secs_f32() / DOT_PERIOD.as_secs_f32());
    dot.with_animation(
        ("typing-dot", index),
        Animation::new(DOT_PERIOD)
            .repeat()
            .with_easing(move |delta| {
                let t = (delta + offset).rem_euclid(1.);
                let wave = (t * std::f32::consts::TAU).sin() * 0.5 + 0.5;
                0.4 + 0.6 * wave
            }),
        |dot, opacity| dot.opacity(opacity),
    )
    .into_any_element()
}
