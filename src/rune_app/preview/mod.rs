pub mod compositor;
pub mod frame;
pub mod shared;
pub mod state;

use std::sync::Arc;

use rune::{App, Cx, El, Tx, col, el, row, text};

pub use crate::rune_app::preview::compositor::{
    MAX_PREVIEW_GPU_BYTES, PAINT_IMMEDIATE_BYTES, PREVIEW_EFFECT_MARK, PREVIEW_EVENT_HEIGHT,
    PREVIEW_EVENT_WIDTH, PREVIEW_MAX_TEXTURE_EDGE, PREVIEW_PARAMS_BYTES, PREVIEW_STORAGE_BYTES,
    PreviewCompositor, preview_gpu_bytes, validate_gpu_capabilities,
};
pub use crate::rune_app::preview::frame::{
    MAX_PREVIEW_MEMORY_BYTES, PREVIEW_BACKGROUND_RGBA, PREVIEW_DEFAULT_ASPECT_RATIO,
    PREVIEW_NEGATIVE_RGBA, PREVIEW_PALETTE, PREVIEW_POSITIVE_RGBA, PREVIEW_RGBA_BYTES_PER_PIXEL,
    PreviewFrame, PreviewFrameError, preview_palette_rgba, validate_preview_memory_bytes,
};
pub use crate::rune_app::preview::shared::{
    DEFAULT_PREVIEW_QUEUE_FRAMES, PaintEvidence, PreviewCounters, PreviewError, PreviewFrameSender,
    PreviewShared,
};
pub use crate::rune_app::preview::state::{
    PreviewEvent, PreviewMode, PreviewState, PreviewViewport,
};
use crate::rune_app::state::AppState;
use crate::rune_ui::primitives::action_button;
use crate::rune_ui::tokens::{
    HAIRLINE_REM, PREVIEW_PLAYHEAD_HEIGHT_REM, PREVIEW_PLAYHEAD_RADIUS_REM,
    PREVIEW_PLAYHEAD_WIDTH_REM, RADIUS_LG_REM, SPACE_SM_REM, SPACE_XS_REM, rem_size_for_width,
};

pub fn attach(app: App<AppState>) -> App<AppState> {
    let handle = app.handle();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || handle.wake());
    let compositor = PreviewCompositor::with_wake(wake);
    let shared_slot = compositor.shared_slot();
    let encoded_slot = Arc::clone(&shared_slot);
    let presented_slot = Arc::clone(&shared_slot);
    app.compositor(compositor)
        .on_frame_drawn(|rt| {
            rt.state.preview.confirm_frame_drawn();
        })
        .on_frame_encoded(move |encoded| {
            if let Some(shared) = encoded_slot.get() {
                shared.record_encoded_frame(encoded);
            }
        })
        .on_frame_presented(move |presented| {
            if let Some(shared) = presented_slot.get() {
                shared.record_frame_presented(presented);
            }
        })
}

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let preview = &app.preview;
    let rem = rem_size_for_width(cx.window_width());
    let surface = rune::Color::srgb(0x202329);
    let fallback = rune::Color::srgb(0x191c21);
    let border = rune::Color::srgb(0x414750);
    let accent = rune::Color::srgb(0x9bc3ff);
    let text_color = rune::Color::srgb(0xf3f4f6);
    let aspect = preview.aspect_ratio();
    let hidden = preview.is_hidden();
    let control_label = match preview.mode() {
        PreviewMode::Live => "Pause preview",
        PreviewMode::Paused => "Resume preview",
        PreviewMode::Frozen { .. } => "Unfreeze preview",
        PreviewMode::Hidden => "Show preview",
    };
    let mut viewport = row()
        .key("preview-viewport")
        .role("group")
        .label("Event preview viewport")
        .description("Scroll or pinch to zoom, drag to pan. Space toggles preview pause.")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .gap(rem * SPACE_SM_REM)
        .clip_rounded(rem * RADIUS_LG_REM)
        .fill(fallback)
        .child(
            el().key("preview-fallback")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(fallback),
        );
    if hidden {
        viewport = viewport.child(
            col()
                .key("preview-hidden")
                .role("status")
                .label("Preview hidden")
                .items_center()
                .justify_center()
                .gap(rem * SPACE_XS_REM)
                .fill(surface)
                .child(text("Preview hidden").color(text_color)),
        );
    } else {
        let slot = rune::effect(PREVIEW_EFFECT_MARK)
            .key("preview-effect")
            .role("img")
            .label("Event preview")
            .description("Live event camera preview")
            .effect_fallback(fallback)
            .effect_fallback_border(rem * HAIRLINE_REM, border)
            .live_scale(&preview.zoom)
            .live_offset(&preview.pan);
        viewport = viewport.child(if preview.fit {
            slot.aspect_fit(aspect)
        } else {
            slot.w_full().h_full()
        });
    }
    let toggle = action_button(
        "preview-toggle-pause",
        control_label,
        true,
        |state: &mut AppState, _tx: &mut Tx| match state.preview.toggle_pause() {
            Ok(_) => {}
            Err(error) => state.preview.latch_error(error),
        },
    );
    let fit = action_button(
        "preview-reset-view",
        "Fit preview",
        true,
        |state: &mut AppState, _tx: &mut Tx| {
            state.preview.reset_view();
        },
    );
    let zoom_in = action_button(
        "preview-zoom-in",
        "Zoom in",
        true,
        |state: &mut AppState, _tx: &mut Tx| {
            state.preview.zoom_by(1.25);
        },
    );
    let zoom_out = action_button(
        "preview-zoom-out",
        "Zoom out",
        true,
        |state: &mut AppState, _tx: &mut Tx| {
            state.preview.zoom_by(0.8);
        },
    );
    let playhead = el()
        .key("preview-playhead")
        .role("progressbar")
        .label("Playhead")
        .h(rem * PREVIEW_PLAYHEAD_HEIGHT_REM)
        .w(rem * PREVIEW_PLAYHEAD_WIDTH_REM)
        .radius(rem * PREVIEW_PLAYHEAD_RADIUS_REM)
        .origin(0.0, 0.5)
        .fill(accent)
        .live_w_frac(&preview.playhead);
    let controls = row()
        .key("preview-controls")
        .role("toolbar")
        .label("Preview controls")
        .w_full()
        .items_center()
        .gap(rem * SPACE_SM_REM)
        .fill(surface)
        .child(toggle)
        .child(fit)
        .child(zoom_in)
        .child(zoom_out)
        .child(playhead);
    col()
        .key("preview-root")
        .role("group")
        .label("Preview")
        .w_full()
        .h_full()
        .gap(rem * SPACE_SM_REM)
        .fill(surface)
        .child(viewport)
        .child(controls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn preview_view_exposes_keyed_pane_effect_fallback_and_controls() {
        let mut rt = Runtime::new(
            AppState::default(),
            view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("preview-root").is_some());
        assert!(rt.find("preview-viewport").is_some());
        assert!(rt.presented("preview-fallback").is_some());
        let effect = rt.presented("preview-effect").expect("preview effect slot");
        assert!(effect.0[2] > 0.0);
        assert!(effect.0[3] > 0.0);
        assert!(rt.presented("preview-controls").is_some());
        assert!(rt.find("preview-toggle-pause").is_some());
        assert!(rt.find("preview-reset-view").is_some());
        assert!(rt.find("preview-zoom-in").is_some());
        assert!(rt.find("preview-zoom-out").is_some());
        assert!(rt.find("preview-playhead").is_some());
    }

    #[test]
    fn preview_view_pause_resume_fit_and_hidden_states_update_the_tree() {
        let mut rt = Runtime::new(
            AppState::default(),
            view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.try_click("preview-toggle-pause")
            .expect("pause preview button");
        assert_eq!(rt.state.preview.mode(), PreviewMode::Paused);
        rt.frame(0.016);
        assert!(rt.find("preview-toggle-pause").is_some());
        rt.try_click("preview-toggle-pause")
            .expect("resume preview button");
        assert_eq!(rt.state.preview.mode(), PreviewMode::Live);
        let _ = rt.state.preview.set_zoom(3.0);
        let _ = rt.state.preview.set_pan([20.0, -10.0]);
        rt.frame(0.032);
        rt.try_click("preview-reset-view")
            .expect("fit preview button");
        assert_eq!(rt.state.preview.zoom(), 1.0);
        assert_eq!(rt.state.preview.pan(), [0.0, 0.0]);
        rt.state
            .preview
            .transition(PreviewEvent::Hide)
            .expect("hide preview");
        rt.invalidate();
        rt.frame(0.048);
        let hidden_elements = rt.elements();
        assert!(!hidden_elements
            .iter()
            .any(|element| !element.exiting && element.key.as_deref() == Some("preview-effect")));
        assert!(hidden_elements
            .iter()
            .any(|element| !element.exiting && element.key.as_deref() == Some("preview-hidden")));
        rt.try_click("preview-toggle-pause")
            .expect("show preview button");
        assert_eq!(rt.state.preview.mode(), PreviewMode::Live);
        rt.frame(0.064);
        assert!(rt
            .elements()
            .iter()
            .any(|element| !element.exiting && element.key.as_deref() == Some("preview-effect")));
    }

    #[test]
    fn compositor_exposes_a_shared_slot_for_app_frame_hooks() {
        let compositor = PreviewCompositor::default();
        let slot = compositor.shared_slot();
        assert!(slot.get().is_none());
    }
}
