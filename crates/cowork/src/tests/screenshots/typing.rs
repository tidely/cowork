//! A remote participant's typing chip on the top-bar avatars.

use anyhow::Context as _;
use gpui::{AppContext as _, point, px};
use image::RgbaImage;
use uuid::Uuid;

use super::SceneContext;
use crate::{
    participant::ParticipantId, tests::test_thread, thread::ThreadStore, thread_draft::ThreadDraft,
};

pub(super) fn scene(context: &SceneContext) -> anyhow::Result<()> {
    let host = ParticipantId::new();
    let ada = ParticipantId::new();
    let bo = ParticipantId::new();
    let thread_id = Uuid::new_v4();
    let mut stage = context.open(|_, cx| {
        let thread = cx.new(|cx| {
            let mut thread = test_thread(thread_id, Vec::new(), ThreadDraft::new(host));
            thread.apply_for_test(named(host, "Quinn"), cx);
            thread.apply_for_test(named(ada, "Ada"), cx);
            thread
        });
        let store = cx.new(|cx| ThreadStore::with_recents([thread], cx));
        (store, Some(thread_id))
    })?;
    stage.update(|cowork, _, cx| {
        cowork.profile.name = Some("Quinn".into());
        let thread = cowork.active_thread(cx).expect("the chat");
        thread.update(cx, |thread, cx| thread.note_remote_edit(ada, cx));
    })?;

    // The fade and the slot slide start on the first frame. Let both finish
    // before taking the picture.
    stage.draw()?;
    stage.advance(std::time::Duration::from_millis(180));
    stage.capture("1-one-typist")?;

    stage.update(|cowork, _, cx| {
        let thread = cowork.active_thread(cx).expect("the chat");
        thread.update(cx, |thread, cx| {
            thread.apply_for_test(named(bo, "Bo"), cx);
        });
    })?;
    stage.draw()?;
    stage.advance(std::time::Duration::from_millis(180));
    let device = stage.frame()?;
    save_chip_crops(&stage, &device, ada.color())?;
    stage.capture("3-typist-in-front")?;

    let (x, y) = avatar_center(&device, ada.color()).context("Ada's avatar in the top bar")?;
    // The renderer draws at scale 2; pointer coordinates are logical pixels.
    stage.hover(point(px(x as f32 / 2.), px(y as f32 / 2.)))?;
    stage.capture("2-tooltip")?;
    Ok(())
}

fn named(participant: ParticipantId, name: &str) -> crate::protocol::HostMessage {
    crate::protocol::HostMessage::ParticipantJoined {
        participant: participant.into_bytes(),
        profile: crate::protocol::Profile {
            name: Some(name.to_owned()),
            picture: None,
            appearance: None,
        },
    }
}

fn avatar_center(image: &RgbaImage, color: u32) -> Option<(u32, u32)> {
    let bounds = color_bounds(image, color)?;
    Some((bounds.0 + bounds.2 / 2, bounds.1 + bounds.3 / 2))
}

fn save_chip_crops(stage: &super::Stage, image: &RgbaImage, color: u32) -> anyhow::Result<()> {
    let (x, y, width, height) = color_bounds(image, color).context("Ada's avatar pixels")?;
    // The circle's fill stops short of the border the chip overlaps, so the
    // crop is padded past the color bounds.
    let pad = 14;
    let left = x.saturating_sub(pad);
    let top = y.saturating_sub(pad);
    let right = (x + width + pad).min(image.width());
    let bottom = (y + height + pad).min(image.height());
    let crop = image::imageops::crop_imm(image, left, top, right - left, bottom - top).to_image();
    stage.save_image("4-chip-2x", &crop)?;
    let enlarged = image::imageops::resize(
        &crop,
        crop.width() * 2,
        crop.height() * 2,
        image::imageops::FilterType::Nearest,
    );
    stage.save_image("4-chip-4x", &enlarged)?;
    Ok(())
}

/// Bounding box of pixels close to `color` in the top bar, as (x, y, w, h).
fn color_bounds(image: &RgbaImage, color: u32) -> Option<(u32, u32, u32, u32)> {
    let (red, green, blue) = (
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
    );
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0;
    let mut max_y = 0;
    let mut found = false;
    // The bar is 36 logical pixels, drawn at scale 2.
    let limit_y = 36 * 2 + 8;
    for (x, y, pixel) in image.enumerate_pixels() {
        if y > limit_y {
            continue;
        }
        if pixel[3] > 200
            && pixel[0].abs_diff(red) < 28
            && pixel[1].abs_diff(green) < 28
            && pixel[2].abs_diff(blue) < 28
        {
            found = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    found.then_some((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
}
