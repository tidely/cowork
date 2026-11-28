//! The empty-draft placeholder.

use gpui::AppContext as _;

use super::SceneContext;
use crate::thread::ThreadStore;

pub(super) fn scene(context: &SceneContext) -> anyhow::Result<()> {
    let mut stage = context.open(|_, cx| (cx.new(|_| ThreadStore::default()), None))?;
    stage.update(|cowork, window, cx| {
        window.activate_window();
        cowork.focus_composer(window, cx);
    })?;
    stage.capture("1-empty")?;
    Ok(())
}
