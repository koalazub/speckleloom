use super::model::{BUCKET_US, GRAPH_WINDOW_US};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PiezoViewport {
    Live { zoom: f32 },
    Anchored { zoom: f32, end_us: u64 },
}

impl Default for PiezoViewport {
    fn default() -> Self {
        Self::Live { zoom: 1.0 }
    }
}

impl PiezoViewport {
    pub const MAX_ZOOM: f32 = 100.0;
    pub const MIN_SELECTION_US: u64 = 10 * BUCKET_US;

    pub fn zoom(&self) -> f32 {
        match self {
            Self::Live { zoom } | Self::Anchored { zoom, .. } => *zoom,
        }
    }

    fn anchored_end_us(&self) -> Option<u64> {
        match self {
            Self::Live { .. } => None,
            Self::Anchored { end_us, .. } => Some(*end_us),
        }
    }

    pub fn visible_span_us(&self) -> u64 {
        (((GRAPH_WINDOW_US as f32) / self.zoom().clamp(1.0, Self::MAX_ZOOM)).round() as u64)
            .max(BUCKET_US)
    }

    pub fn visible_window(&self, frame_start_us: u64, frame_end_us: u64) -> (u64, u64) {
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(BUCKET_US));
        if frame_span <= span {
            return (frame_start_us, frame_end_us);
        }
        let end = self
            .anchored_end_us()
            .unwrap_or(frame_end_us)
            .clamp(frame_start_us + span, frame_end_us);
        (end - span, end)
    }

    pub fn zoom_at(&mut self, frame_start_us: u64, frame_end_us: u64, fraction: f32, factor: f32) {
        let (start, end) = self.visible_window(frame_start_us, frame_end_us);
        let fraction = fraction.clamp(0.0, 1.0);
        let anchor = start as f64 + f64::from(fraction) * (end - start) as f64;
        let zoom = (self.zoom() * factor).clamp(1.0, Self::MAX_ZOOM);
        if zoom <= 1.0 {
            *self = Self::Live { zoom: 1.0 };
            return;
        }
        let span = ((GRAPH_WINDOW_US as f32) / zoom).round() as f64;
        let new_end = anchor + (1.0 - f64::from(fraction)) * span;
        *self = Self::Anchored {
            zoom,
            end_us: new_end.round().clamp(0.0, u64::MAX as f64) as u64,
        };
    }

    pub fn pan_by(&mut self, frame_start_us: u64, frame_end_us: u64, delta_us: i64) {
        let (_, end) = self.visible_window(frame_start_us, frame_end_us);
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(BUCKET_US));
        let next =
            (end as i64 + delta_us).clamp((frame_start_us + span) as i64, frame_end_us as i64);
        *self = Self::Anchored {
            zoom: self.zoom(),
            end_us: next.max(0) as u64,
        };
    }

    pub fn zoom_to_span(&mut self, span_us: u64) {
        let zoom = ((GRAPH_WINDOW_US as f32) / span_us.max(1) as f32).clamp(1.0, Self::MAX_ZOOM);
        *self = Self::Live { zoom };
    }

    pub fn show_range(&mut self, start_us: u64, end_us: u64) {
        let span = end_us.saturating_sub(start_us).max(1) as f32;
        let zoom = ((GRAPH_WINDOW_US as f32) / span).clamp(1.0, Self::MAX_ZOOM);
        *self = Self::Anchored { zoom, end_us };
    }

    pub fn reset(&mut self) {
        *self = Self::Live { zoom: 1.0 };
    }
}
