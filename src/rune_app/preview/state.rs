use std::sync::Arc;

use rune::Live;

use crate::rune_app::preview::frame::{PREVIEW_DEFAULT_ASPECT_RATIO, PreviewFrame};
use crate::rune_app::preview::shared::{
    PaintEvidence, PreviewCounters, PreviewError, PreviewFrameSender, PreviewShared,
};
use crate::rune_ui::{MAX_ZOOM, MIN_ZOOM};

const PAN_LIMIT: f32 = 10_000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewMode {
    #[default]
    Live,
    Paused,
    Frozen {
        sequence: u64,
    },
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewEvent {
    Pause,
    Resume,
    Freeze,
    Unfreeze,
    Hide,
    Show,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewViewport {
    pub width_px: u32,
    pub height_px: u32,
    pub resized: bool,
    pub resize_generation: u64,
}

pub struct PreviewState {
    shared: Arc<PreviewShared>,
    mode: PreviewMode,
    pub fit: bool,
    viewport: PreviewViewport,
    pub zoom: Live<f32>,
    pub pan: Live<[f32; 2]>,
    pub playhead: Live<f32>,
    retained: Option<Arc<PreviewFrame>>,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self::with_shared(Arc::new(PreviewShared::default()))
    }
}

impl PreviewState {
    pub fn with_queue_budget(max_frames: usize, max_bytes: usize) -> Self {
        Self::with_shared(Arc::new(PreviewShared::with_limits(max_frames, max_bytes)))
    }

    fn with_shared(shared: Arc<PreviewShared>) -> Self {
        Self {
            shared,
            mode: PreviewMode::Live,
            fit: true,
            viewport: PreviewViewport::default(),
            zoom: Live::new(1.0),
            pan: Live::new([0.0, 0.0]),
            playhead: Live::new(0.0),
            retained: None,
        }
    }

    pub(crate) fn shared_handle(&self) -> Arc<PreviewShared> {
        Arc::clone(&self.shared)
    }

    pub fn frame_sender(&self) -> PreviewFrameSender {
        PreviewFrameSender::new(Arc::clone(&self.shared))
    }

    pub fn install_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.shared.install_wake(wake);
    }

    pub fn submit_frame(&self, frame: PreviewFrame) -> Result<u64, PreviewError> {
        self.shared.submit_frame(Arc::new(frame))
    }

    pub fn mode(&self) -> PreviewMode {
        self.mode
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.mode, PreviewMode::Paused)
    }

    pub fn is_frozen(&self) -> bool {
        matches!(self.mode, PreviewMode::Frozen { .. })
    }

    pub fn is_hidden(&self) -> bool {
        matches!(self.mode, PreviewMode::Hidden)
    }

    pub fn frozen_sequence(&self) -> Option<u64> {
        match self.mode {
            PreviewMode::Frozen { sequence } => Some(sequence),
            _ => None,
        }
    }

    pub fn transition(&mut self, event: PreviewEvent) -> Result<PreviewMode, PreviewError> {
        let invalid = |mode: PreviewMode, event: PreviewEvent| PreviewError::InvalidTransition {
            from: mode,
            event,
        };
        let next = match (self.mode, event) {
            (PreviewMode::Live, PreviewEvent::Pause) => PreviewMode::Paused,
            (PreviewMode::Paused, PreviewEvent::Pause) => PreviewMode::Paused,
            (PreviewMode::Live, PreviewEvent::Resume) => PreviewMode::Live,
            (PreviewMode::Paused, PreviewEvent::Resume) => PreviewMode::Live,
            (PreviewMode::Frozen { .. }, PreviewEvent::Unfreeze) => PreviewMode::Live,
            (PreviewMode::Live, PreviewEvent::Unfreeze) => PreviewMode::Live,
            (PreviewMode::Paused, PreviewEvent::Unfreeze) => PreviewMode::Paused,
            (PreviewMode::Live | PreviewMode::Paused, PreviewEvent::Freeze) => {
                let Some(frame) = self.retained.as_ref() else {
                    return Err(PreviewError::NoFrameAvailable);
                };
                PreviewMode::Frozen {
                    sequence: frame.sequence,
                }
            }
            (PreviewMode::Frozen { .. }, PreviewEvent::Freeze) => self.mode,
            (_, PreviewEvent::Hide) => PreviewMode::Hidden,
            (PreviewMode::Hidden, PreviewEvent::Show) => PreviewMode::Live,
            (
                PreviewMode::Live | PreviewMode::Paused | PreviewMode::Frozen { .. },
                PreviewEvent::Show,
            ) => self.mode,
            (PreviewMode::Hidden, _) => return Err(invalid(self.mode, event)),
            (PreviewMode::Frozen { .. }, PreviewEvent::Pause | PreviewEvent::Resume) => {
                return Err(invalid(self.mode, event));
            }
        };
        if next == self.mode {
            return Ok(self.mode);
        }
        if next == PreviewMode::Hidden {
            self.retained = None;
            self.shared.set_hidden(true);
            self.shared.set_display_active(false);
        } else if next == PreviewMode::Live {
            if self.mode == PreviewMode::Hidden {
                self.shared.set_hidden(false);
            }
            self.shared.set_display_active(true);
        } else {
            if self.mode == PreviewMode::Hidden {
                self.shared.set_hidden(false);
            }
            self.shared.set_display_active(false);
        }
        self.mode = next;
        Ok(self.mode)
    }

    pub fn toggle_pause(&mut self) -> Result<PreviewMode, PreviewError> {
        let event = match self.mode {
            PreviewMode::Live => PreviewEvent::Pause,
            PreviewMode::Paused => PreviewEvent::Resume,
            PreviewMode::Frozen { .. } => PreviewEvent::Unfreeze,
            PreviewMode::Hidden => PreviewEvent::Show,
        };
        self.transition(event)
    }

    pub fn freeze_frame(&mut self, frame: Arc<PreviewFrame>) -> Result<PreviewMode, PreviewError> {
        if self.mode == PreviewMode::Hidden {
            return Err(PreviewError::InvalidTransition {
                from: self.mode,
                event: PreviewEvent::Freeze,
            });
        }
        let sequence = frame.sequence;
        self.retained = Some(frame);
        self.mode = PreviewMode::Frozen { sequence };
        self.shared.set_display_active(false);
        Ok(self.mode)
    }

    pub fn pause(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Pause)
    }

    pub fn resume(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Resume)
    }

    pub fn freeze(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Freeze)
    }

    pub fn unfreeze(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Unfreeze)
    }

    pub fn hide(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Hide)
    }

    pub fn show(&mut self) -> Result<PreviewMode, PreviewError> {
        self.transition(PreviewEvent::Show)
    }

    pub fn is_visible(&self) -> bool {
        !self.is_hidden()
    }

    pub fn current_frame(&self) -> Option<&Arc<PreviewFrame>> {
        self.retained.as_ref()
    }

    pub fn current_sequence(&self) -> Option<u64> {
        self.retained.as_ref().map(|frame| frame.sequence)
    }

    pub fn aspect_ratio(&self) -> f32 {
        self.retained
            .as_ref()
            .map_or(PREVIEW_DEFAULT_ASPECT_RATIO, |frame| frame.aspect_ratio())
    }

    pub(crate) fn record_displayed_frame(&mut self, frame: Arc<PreviewFrame>) {
        self.retained = Some(frame);
    }

    pub(crate) fn frame_for_render(
        &mut self,
        current_sequence: Option<u64>,
    ) -> Option<Arc<PreviewFrame>> {
        match self.mode {
            PreviewMode::Live => self.shared.take_latest_pending(),
            PreviewMode::Paused => {
                let retained = self.retained.as_ref()?;
                if current_sequence != Some(retained.sequence) {
                    Some(Arc::clone(retained))
                } else {
                    None
                }
            }
            PreviewMode::Hidden => None,
            PreviewMode::Frozen { sequence } => {
                let retained = self.retained.as_ref()?;
                if retained.sequence == sequence && current_sequence != Some(sequence) {
                    Some(Arc::clone(retained))
                } else {
                    None
                }
            }
        }
    }

    pub fn viewport(&self) -> PreviewViewport {
        self.viewport
    }

    pub fn observe_viewport(&mut self, width_px: u32, height_px: u32) -> bool {
        if width_px == 0 || height_px == 0 {
            return false;
        }
        if self.viewport.width_px == width_px && self.viewport.height_px == height_px {
            return false;
        }
        let had_size = self.viewport.width_px > 0 && self.viewport.height_px > 0;
        self.viewport.width_px = width_px;
        self.viewport.height_px = height_px;
        if had_size {
            self.viewport.resized = true;
            self.viewport.resize_generation = self.viewport.resize_generation.saturating_add(1);
        }
        true
    }

    pub fn acknowledge_resize(&mut self) -> bool {
        let was_resized = self.viewport.resized;
        self.viewport.resized = false;
        was_resized
    }

    pub fn resized(&self) -> bool {
        self.viewport.resized
    }

    pub fn zoom(&self) -> f32 {
        self.zoom.get()
    }

    pub fn set_zoom(&self, zoom: f32) -> bool {
        let zoom = if zoom.is_finite() {
            zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            self.zoom.get()
        };
        self.zoom.set(zoom)
    }

    pub fn zoom_by(&self, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        self.set_zoom(self.zoom.get() * factor)
    }

    pub fn pan(&self) -> [f32; 2] {
        self.pan.get()
    }

    pub fn set_pan(&self, pan: [f32; 2]) -> bool {
        let [current_x, current_y] = self.pan.get();
        let [pan_x, pan_y] = pan;
        let x = if pan_x.is_finite() {
            pan_x.clamp(-PAN_LIMIT, PAN_LIMIT)
        } else {
            current_x
        };
        let y = if pan_y.is_finite() {
            pan_y.clamp(-PAN_LIMIT, PAN_LIMIT)
        } else {
            current_y
        };
        self.pan.set([x, y])
    }

    pub fn pan_by(&self, dx: f32, dy: f32) -> bool {
        if !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        let [current_x, current_y] = self.pan.get();
        self.set_pan([current_x + dx, current_y + dy])
    }

    pub fn playhead(&self) -> f32 {
        self.playhead.get()
    }

    pub fn set_playhead(&self, fraction: f32) -> bool {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.playhead.set(fraction)
    }

    pub fn reset_view(&self) -> bool {
        let zoom_changed = self.zoom.set(1.0);
        let pan_changed = self.pan.set([0.0, 0.0]);
        zoom_changed || pan_changed
    }

    pub fn set_fit(&mut self, fit: bool) -> bool {
        if self.fit == fit {
            return false;
        }
        self.fit = fit;
        self.reset_view();
        true
    }

    pub fn counters(&self) -> PreviewCounters {
        self.shared.counters()
    }

    pub fn paint_evidence(&self) -> Option<PaintEvidence> {
        self.shared.counters().paint_evidence
    }

    pub fn presented_evidence(&self) -> Option<PaintEvidence> {
        self.shared.counters().presented_evidence
    }

    pub fn confirm_frame_drawn(&self) -> bool {
        self.shared.confirm_frame_drawn()
    }

    pub fn latch_error(&self, error: PreviewError) {
        self.shared.latch_error(error);
    }

    pub fn clear_error(&self) {
        self.shared.clear_error();
    }

    pub fn last_error(&self) -> Option<PreviewError> {
        self.shared.last_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::preview::frame::PreviewFrame;

    fn frame(sequence: u64) -> Arc<PreviewFrame> {
        Arc::new(
            PreviewFrame::from_compact(sequence, sequence * 10, vec![1, 2, 0, 0], 2, 2, 2, 2)
                .expect("preview state frame fixture"),
        )
    }

    #[test]
    fn default_state_and_view_controls_start_in_live_fit_mode() {
        let mut state = PreviewState::default();
        assert_eq!(state.mode(), PreviewMode::Live);
        assert!(state.fit);
        assert_eq!(state.zoom(), 1.0);
        assert_eq!(state.pan(), [0.0, 0.0]);
        assert_eq!(state.playhead(), 0.0);
        assert_eq!(state.aspect_ratio(), PREVIEW_DEFAULT_ASPECT_RATIO);
        assert!(state.current_frame().is_none());
        assert!(!state.is_paused());
        assert!(!state.is_frozen());
        assert!(!state.is_hidden());
        assert!(state.last_error().is_none());
        assert!(!state.zoom_by(f32::NAN));
        assert!(state.set_zoom(4.0));
        assert_eq!(state.zoom(), 4.0);
        assert!(state.set_zoom(100.0));
        assert_eq!(state.zoom(), MAX_ZOOM);
        assert!(state.set_zoom(0.1));
        assert_eq!(state.zoom(), MIN_ZOOM);
        assert!(state.pan_by(12.0, -7.0));
        assert_eq!(state.pan(), [12.0, -7.0]);
        assert!(state.set_pan([f32::INFINITY, 200_000.0]));
        assert_eq!(state.pan(), [12.0, PAN_LIMIT]);
        assert!(state.set_playhead(0.25));
        assert_eq!(state.playhead(), 0.25);
        assert!(state.set_playhead(2.0));
        assert_eq!(state.playhead(), 1.0);
        assert!(state.reset_view());
        assert_eq!(state.zoom(), 1.0);
        assert_eq!(state.pan(), [0.0, 0.0]);
        assert!(!state.reset_view());
        assert!(state.set_fit(false));
        assert!(!state.fit);
        let _ = state.set_zoom(3.0);
        assert!(state.set_fit(true));
        assert!(state.fit);
        assert_eq!(state.zoom(), 1.0);
    }

    #[test]
    fn pause_resume_freeze_unfreeze_and_hide_transitions_retain_or_clear_frames() {
        let mut state = PreviewState::with_queue_budget(2, 1024);
        assert!(matches!(
            state.transition(PreviewEvent::Freeze),
            Err(PreviewError::NoFrameAvailable)
        ));
        assert_eq!(state.mode(), PreviewMode::Live);
        state.record_displayed_frame(frame(1));
        assert_eq!(state.current_sequence(), Some(1));
        assert_eq!(
            state.transition(PreviewEvent::Pause).expect("pause"),
            PreviewMode::Paused
        );
        assert!(state.is_paused());
        assert_eq!(state.current_sequence(), Some(1));
        state
            .submit_frame(PreviewFrame::from_compact(2, 20, vec![0; 4], 2, 2, 2, 2).expect("frame"))
            .expect("paused queue accepts bounded frame");
        assert!(state.frame_for_render(Some(1)).is_none());
        assert_eq!(
            state
                .frame_for_render(None)
                .expect("paused retained frame reloads")
                .sequence,
            1
        );
        assert_eq!(state.counters().backlog_frames, 1);
        assert_eq!(
            state.transition(PreviewEvent::Freeze).expect("freeze"),
            PreviewMode::Frozen { sequence: 1 }
        );
        assert!(state.is_frozen());
        assert_eq!(state.frozen_sequence(), Some(1));
        assert!(matches!(
            state.transition(PreviewEvent::Pause),
            Err(PreviewError::InvalidTransition { .. })
        ));
        assert!(matches!(
            state.transition(PreviewEvent::Resume),
            Err(PreviewError::InvalidTransition { .. })
        ));
        assert!(matches!(
            state.transition(PreviewEvent::Unfreeze),
            Ok(PreviewMode::Live)
        ));
        let resumed = state
            .frame_for_render(Some(1))
            .expect("latest queued frame");
        assert_eq!(resumed.sequence, 2);
        assert_eq!(state.counters().backlog_frames, 0);
        state.record_displayed_frame(Arc::clone(&resumed));
        assert_eq!(
            state.transition(PreviewEvent::Pause).expect("pause again"),
            PreviewMode::Paused
        );
        assert_eq!(
            state
                .transition(PreviewEvent::Resume)
                .expect("resume again"),
            PreviewMode::Live
        );
        assert_eq!(state.current_sequence(), Some(2));
        assert_eq!(
            state.transition(PreviewEvent::Hide).expect("hide"),
            PreviewMode::Hidden
        );
        assert!(state.is_hidden());
        assert!(state.current_frame().is_none());
        assert_eq!(state.counters().backlog_frames, 0);
        assert!(
            state
                .submit_frame(
                    PreviewFrame::from_compact(3, 30, vec![0; 4], 2, 2, 2, 2).expect("frame")
                )
                .is_ok()
        );
        assert_eq!(state.counters().dropped_frames, 1);
        assert_eq!(state.counters().backlog_frames, 0);
        assert!(matches!(
            state.transition(PreviewEvent::Pause),
            Err(PreviewError::InvalidTransition { .. })
        ));
        assert_eq!(
            state.transition(PreviewEvent::Show).expect("show"),
            PreviewMode::Live
        );
        assert!(state.current_frame().is_none());
        state
            .submit_frame(PreviewFrame::from_compact(4, 40, vec![0; 4], 2, 2, 2, 2).expect("frame"))
            .expect("submit visible frame");
        assert_eq!(
            state
                .frame_for_render(None)
                .expect("visible frame")
                .sequence,
            4
        );
    }

    #[test]
    fn frozen_frame_retains_until_unfreeze_and_supports_spatial_snapshot() {
        let mut state = PreviewState::with_queue_budget(2, 1024);
        assert_eq!(
            state.freeze_frame(frame(7)).expect("freeze supplied frame"),
            PreviewMode::Frozen { sequence: 7 }
        );
        let initial_upload = state
            .frame_for_render(None)
            .expect("frozen frame uploads when the engine has no texture");
        assert_eq!(initial_upload.sequence, 7);
        assert_eq!(state.frame_for_render(Some(7)), None);
        let upload = state
            .frame_for_render(Some(6))
            .expect("texture mismatch reloads frozen frame");
        assert_eq!(upload.sequence, 7);
        state
            .submit_frame(PreviewFrame::from_compact(8, 80, vec![0; 4], 2, 2, 2, 2).expect("frame"))
            .expect("frozen queue accepts live frame");
        assert_eq!(state.current_sequence(), Some(7));
        assert_eq!(state.counters().backlog_frames, 1);
        assert_eq!(
            state.transition(PreviewEvent::Unfreeze).expect("unfreeze"),
            PreviewMode::Live
        );
        assert_eq!(
            state
                .frame_for_render(Some(7))
                .expect("live frame")
                .sequence,
            8
        );
        assert_eq!(
            state.transition(PreviewEvent::Hide).expect("hide"),
            PreviewMode::Hidden
        );
        assert!(matches!(
            state.freeze_frame(frame(9)),
            Err(PreviewError::InvalidTransition { .. })
        ));
    }

    #[test]
    fn viewport_resize_retains_frame_and_tracks_generation_until_acknowledged() {
        let mut state = PreviewState::with_queue_budget(2, 1024);
        let retained = frame(5);
        state.record_displayed_frame(Arc::clone(&retained));
        assert!(state.observe_viewport(1280, 720));
        assert!(!state.viewport().resized);
        assert_eq!(state.viewport().resize_generation, 0);
        assert!(!state.observe_viewport(1280, 720));
        assert!(!state.observe_viewport(0, 720));
        assert!(state.observe_viewport(1600, 900));
        let viewport = state.viewport();
        assert!(viewport.resized);
        assert_eq!(viewport.resize_generation, 1);
        assert_eq!((viewport.width_px, viewport.height_px), (1600, 900));
        assert!(Arc::ptr_eq(
            state.current_frame().expect("retained frame"),
            &retained
        ));
        assert!(state.acknowledge_resize());
        assert!(!state.resized());
        assert!(!state.acknowledge_resize());
        assert!(state.observe_viewport(1440, 900));
        assert_eq!(state.viewport().resize_generation, 2);
        assert!(state.viewport().resized);
        state.transition(PreviewEvent::Hide).expect("hide");
        assert!(state.current_frame().is_none());
        assert!(state.observe_viewport(1280, 720));
        assert_eq!(state.viewport().resize_generation, 3);
    }

    #[test]
    fn typed_errors_latch_and_counters_stay_within_budget() {
        let state = PreviewState::with_queue_budget(1, 4);
        assert!(matches!(
            state.submit_frame(
                PreviewFrame::from_compact(1, 10, vec![0; 5], 5, 1, 5, 1).expect("frame")
            ),
            Err(PreviewError::QueueBudgetExceeded {
                requested_bytes: 5,
                limit_bytes: 4
            })
        ));
        assert!(matches!(
            state.last_error(),
            Some(PreviewError::QueueBudgetExceeded { .. })
        ));
        assert_eq!(state.counters().rejected_frames, 1);
        assert_eq!(state.counters().error_events, 1);
        state.latch_error(PreviewError::DeviceLost);
        assert_eq!(state.last_error(), Some(PreviewError::DeviceLost));
        assert_eq!(state.counters().error_events, 2);
        state.clear_error();
        assert!(state.last_error().is_none());
        let sender = state.frame_sender();
        sender
            .submit(PreviewFrame::from_compact(2, 20, vec![0; 4], 4, 1, 4, 1).expect("frame"))
            .expect("fits budget");
        assert_eq!(sender.counters().backlog_bytes, 4);
        assert!(state.paint_evidence().is_none());
        assert!(state.presented_evidence().is_none());
    }

    #[test]
    fn state_is_send_and_sync_for_worker_handoff() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PreviewState>();
        assert_send_sync::<PreviewFrameSender>();
    }
}
