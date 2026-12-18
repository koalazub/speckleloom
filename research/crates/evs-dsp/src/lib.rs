pub mod point_process;

use evs_schema::{EventCd, SensorGeometry, TriggerEvent};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateSample {
    pub window_center_sensor_us: u64,
    pub total_hz: f64,
    pub on_hz: f64,
    pub off_hz: f64,
    pub trig_rising_hz: f64,
}

#[derive(Debug)]
enum WindowClock {
    Unstarted,
    Running {
        window_start_us: u64,
        last_t_us: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbsorbOutcome {
    Started,
    Running,
}

impl WindowClock {
    fn absorb(&mut self, t_sensor_us: u64, period_us: u64) -> Result<AbsorbOutcome, DspError> {
        match self {
            Self::Unstarted => {
                *self = Self::Running {
                    window_start_us: t_sensor_us - t_sensor_us % period_us,
                    last_t_us: t_sensor_us,
                };
                Ok(AbsorbOutcome::Started)
            }
            Self::Running { last_t_us, .. } => {
                if t_sensor_us < *last_t_us {
                    return Err(DspError::BackwardsTimestamp {
                        last_us: *last_t_us,
                        next_us: t_sensor_us,
                    });
                }
                *last_t_us = t_sensor_us;
                Ok(AbsorbOutcome::Running)
            }
        }
    }

    fn window_start_us(&self) -> u64 {
        match self {
            Self::Unstarted => 0,
            Self::Running {
                window_start_us, ..
            } => *window_start_us,
        }
    }

    fn resync(&mut self, t_sensor_us: u64, period_us: u64) {
        if let Self::Running {
            window_start_us, ..
        } = self
        {
            *window_start_us = t_sensor_us - t_sensor_us % period_us;
        }
    }

    fn advance(&mut self, period_us: u64) {
        if let Self::Running {
            window_start_us, ..
        } = self
        {
            *window_start_us = window_start_us.saturating_add(period_us);
        }
    }
}

#[derive(Debug)]
pub struct RateMeter {
    window_us: u64,
    clock: WindowClock,
    on_count: u64,
    off_count: u64,
    trig_rising_count: u64,
    pending_samples: Vec<RateSample>,
}

#[derive(Debug, thiserror::Error)]
pub enum DspError {
    #[error("timestamp moved backwards from {last_us} to {next_us}")]
    BackwardsTimestamp { last_us: u64, next_us: u64 },
    #[error("activity plane index {index} exceeds plane length {len}")]
    PixelIndexOutOfRange { index: usize, len: usize },
}

const MAX_CATCHUP_WINDOWS: u32 = 10_000;
const MAX_CATCHUP_FRAME_BYTES: usize = 16 * 1024 * 1024;

impl RateMeter {
    pub fn new(window_us: u64) -> Self {
        Self {
            window_us: window_us.max(1),
            clock: WindowClock::Unstarted,
            on_count: 0,
            off_count: 0,
            trig_rising_count: 0,
            pending_samples: vec![],
        }
    }

    pub fn push_event(&mut self, e: &EventCd) -> Result<(), DspError> {
        self.absorb(e.t_sensor_us)?;
        if e.polarity {
            self.on_count += 1;
        } else {
            self.off_count += 1;
        }
        Ok(())
    }

    pub fn push_trigger(&mut self, t: &TriggerEvent) -> Result<(), DspError> {
        self.absorb(t.t_sensor_us)?;
        if t.id == 0 && t.rising {
            self.trig_rising_count += 1;
        }
        Ok(())
    }

    pub fn advance_to(&mut self, t_sensor_us: u64) -> Result<Vec<RateSample>, DspError> {
        self.absorb(t_sensor_us)?;
        Ok(std::mem::take(&mut self.pending_samples))
    }

    fn absorb(&mut self, t_sensor_us: u64) -> Result<(), DspError> {
        if self.clock.absorb(t_sensor_us, self.window_us)? == AbsorbOutcome::Running {
            self.close_windows_before(t_sensor_us);
        }
        Ok(())
    }

    fn close_windows_before(&mut self, t_sensor_us: u64) {
        let mut windows_filled = 0u32;
        while self.clock.window_start_us().saturating_add(self.window_us) <= t_sensor_us {
            windows_filled += 1;
            if windows_filled > MAX_CATCHUP_WINDOWS {
                self.pending_samples.clear();
                self.on_count = 0;
                self.off_count = 0;
                self.trig_rising_count = 0;
                self.clock.resync(t_sensor_us, self.window_us);
                return;
            }
            let sample = self.take_sample();
            self.pending_samples.push(sample);
        }
    }

    fn take_sample(&mut self) -> RateSample {
        let window_s = self.window_us as f64 / 1e6;
        let s = RateSample {
            window_center_sensor_us: self.clock.window_start_us() + self.window_us / 2,
            total_hz: (self.on_count + self.off_count) as f64 / window_s,
            on_hz: self.on_count as f64 / window_s,
            off_hz: self.off_count as f64 / window_s,
            trig_rising_hz: self.trig_rising_count as f64 / window_s,
        };
        self.on_count = 0;
        self.off_count = 0;
        self.trig_rising_count = 0;
        self.clock.advance(self.window_us);
        s
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivityFrame {
    pub frame_center_sensor_us: u64,
    pub width: u16,
    pub height: u16,
    pub rgb8_row_major: Vec<u8>,
    pub on_count: u64,
    pub off_count: u64,
}

#[derive(Debug)]
pub struct ActivityMapper {
    geometry: SensorGeometry,
    frame_us: u64,
    clock: WindowClock,
    on_plane: Vec<u8>,
    off_plane: Vec<u8>,
    on_count: u64,
    off_count: u64,
    pending_frames: Vec<ActivityFrame>,
}

impl ActivityMapper {
    pub fn new(geometry: SensorGeometry, frame_us: u64) -> Self {
        let n = geometry.pixel_count();
        Self {
            geometry,
            frame_us: frame_us.max(1),
            clock: WindowClock::Unstarted,
            on_plane: vec![0; n],
            off_plane: vec![0; n],
            on_count: 0,
            off_count: 0,
            pending_frames: vec![],
        }
    }

    pub fn push_event(&mut self, e: &EventCd) -> Result<(), DspError> {
        self.absorb(e.t_sensor_us)?;
        if e.x >= self.geometry.width || e.y >= self.geometry.height {
            return Ok(());
        }
        let idx = e.y as usize * self.geometry.width as usize + e.x as usize;
        if e.polarity {
            let len = self.on_plane.len();
            let cell = self
                .on_plane
                .get_mut(idx)
                .ok_or(DspError::PixelIndexOutOfRange { index: idx, len })?;
            bump(cell);
            self.on_count += 1;
        } else {
            let len = self.off_plane.len();
            let cell = self
                .off_plane
                .get_mut(idx)
                .ok_or(DspError::PixelIndexOutOfRange { index: idx, len })?;
            bump(cell);
            self.off_count += 1;
        }
        Ok(())
    }

    pub fn advance_to(&mut self, t_sensor_us: u64) -> Result<Vec<ActivityFrame>, DspError> {
        self.absorb(t_sensor_us)?;
        Ok(std::mem::take(&mut self.pending_frames))
    }

    fn absorb(&mut self, t_sensor_us: u64) -> Result<(), DspError> {
        if self.clock.absorb(t_sensor_us, self.frame_us)? == AbsorbOutcome::Running {
            self.close_frames_before(t_sensor_us);
        }
        Ok(())
    }

    fn close_frames_before(&mut self, t_sensor_us: u64) {
        if self.clock.window_start_us().saturating_add(self.frame_us) > t_sensor_us {
            return;
        }
        let gap_us = t_sensor_us.saturating_sub(self.clock.window_start_us());
        let frames_filled = gap_us / self.frame_us;
        let frame_bytes = self.geometry.pixel_count().saturating_mul(3);
        let max_frames = (MAX_CATCHUP_FRAME_BYTES / frame_bytes.max(1)) as u64;
        if frames_filled > MAX_CATCHUP_WINDOWS as u64 || frames_filled > max_frames {
            self.pending_frames.clear();
            self.on_plane.fill(0);
            self.off_plane.fill(0);
            self.on_count = 0;
            self.off_count = 0;
            self.clock.resync(t_sensor_us, self.frame_us);
            return;
        }
        for _ in 0..frames_filled {
            let frame = self.take_frame();
            self.pending_frames.push(frame);
        }
    }

    fn take_frame(&mut self) -> ActivityFrame {
        let n = self.geometry.pixel_count();
        let mut rgb8_row_major = vec![0u8; n * 3];
        for (pixel, (&on, &off)) in rgb8_row_major
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(self.on_plane.iter().zip(self.off_plane.iter()))
        {
            *pixel = [on, on.min(off), off];
        }
        let f = ActivityFrame {
            frame_center_sensor_us: self.clock.window_start_us() + self.frame_us / 2,
            width: self.geometry.width,
            height: self.geometry.height,
            rgb8_row_major,
            on_count: self.on_count,
            off_count: self.off_count,
        };
        self.on_plane.fill(0);
        self.off_plane.fill(0);
        self.on_count = 0;
        self.off_count = 0;
        self.clock.advance(self.frame_us);
        f
    }
}

fn bump(v: &mut u8) {
    *v = v.saturating_add(1);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpaceTimePoint {
    pub x_px: f32,
    pub y_px: f32,
    pub t_rel_ms: f32,
    pub polarity: bool,
}

#[derive(Debug)]
pub struct SpaceTimeWindow {
    window_us: u64,
    capacity: usize,
    points: Vec<(u64, EventCd)>,
}

impl SpaceTimeWindow {
    pub fn new(window_us: u64, capacity: usize) -> Self {
        Self {
            window_us: window_us.max(1),
            capacity: capacity.max(1),
            points: vec![],
        }
    }

    pub fn push(&mut self, e: &EventCd) {
        self.points.push((e.t_sensor_us, *e));
        let cutoff = e.t_sensor_us.saturating_sub(self.window_us);
        let expired = self.points.partition_point(|(t, _)| *t < cutoff);
        if expired > 0 {
            self.points.drain(..expired);
        }
        let overflow = self.points.len().saturating_sub(self.capacity);
        if overflow > 0 {
            self.points.drain(..overflow);
        }
    }

    pub fn drain(&self) -> Vec<SpaceTimePoint> {
        let Some(&(anchor, _)) = self.points.first() else {
            return vec![];
        };
        self.points
            .iter()
            .map(|(t, e)| SpaceTimePoint {
                x_px: f32::from(e.x),
                y_px: f32::from(e.y),
                t_rel_ms: (*t - anchor) as f32 / 1e3,
                polarity: e.polarity,
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), DspError>;

    const GEO: SensorGeometry = SensorGeometry {
        width: 4,
        height: 4,
    };

    fn ev(t: u64, x: u16, y: u16, pol: bool) -> EventCd {
        EventCd {
            t_sensor_us: t,
            x,
            y,
            polarity: pol,
        }
    }

    #[test]
    fn rates_over_two_windows() -> TestResult {
        let mut m = RateMeter::new(1_000);
        for i in 0..10 {
            m.push_event(&ev(i as u64 * 50, 0, 0, true))?;
        }
        m.push_event(&ev(900, 0, 0, false))?;
        let s1 = m.advance_to(999)?;
        assert!(s1.is_empty(), "window not yet complete");
        m.push_event(&ev(1000, 0, 0, false))?;
        let samples = m.advance_to(1_500)?;
        assert_eq!(samples.len(), 1);
        let sample = samples.first().expect("rate sample");
        assert!((sample.on_hz - 10_000.0).abs() < 1e-6);
        assert!((sample.off_hz - 1_000.0).abs() < 1e-6);
        assert_eq!(sample.window_center_sensor_us, 500);
        Ok(())
    }

    #[test]
    fn backwards_timestamp_is_rejected() -> TestResult {
        let mut m = RateMeter::new(1_000);
        m.push_event(&ev(100, 0, 0, true))?;
        let error = m
            .push_event(&ev(99, 0, 0, false))
            .expect_err("backwards timestamp must fail");
        assert!(matches!(
            error,
            DspError::BackwardsTimestamp {
                last_us: 100,
                next_us: 99
            }
        ));
        m.advance_to(100)?;
        Ok(())
    }

    #[test]
    fn window_clock_starts_aligns_and_rejects_backwards_time() -> TestResult {
        let mut clock = WindowClock::Unstarted;
        assert_eq!(clock.absorb(1_500, 1_000)?, AbsorbOutcome::Started);
        assert_eq!(clock.window_start_us(), 1_000);
        assert_eq!(clock.absorb(1_500, 1_000)?, AbsorbOutcome::Running);
        assert!(matches!(
            clock.absorb(1_499, 1_000),
            Err(DspError::BackwardsTimestamp {
                last_us: 1_500,
                next_us: 1_499
            })
        ));
        clock.advance(1_000);
        assert_eq!(clock.window_start_us(), 2_000);
        clock.resync(5_750, 1_000);
        assert_eq!(clock.window_start_us(), 5_000);
        Ok(())
    }

    #[test]
    fn gap_zero_fills_then_resyncs() -> TestResult {
        let mut m = RateMeter::new(1_000);
        m.push_event(&ev(0, 0, 0, true))?;
        let s = m.advance_to(60_000_000)?;
        assert!(s.is_empty(), "catch-up guard discards the stale backlog");
        m.push_event(&ev(60_000_000 + 500, 1, 1, false))?;
        let s2 = m.advance_to(60_001_000)?;
        assert_eq!(s2.len(), 1);
        let sample = s2.first().expect("rate sample after resync");
        assert!(sample.total_hz > 0.0);
        Ok(())
    }

    #[test]
    fn activity_frame_pixel_colouring() -> TestResult {
        let mut a = ActivityMapper::new(GEO, 1_000);
        a.push_event(&ev(0, 1, 2, true))?;
        a.push_event(&ev(10, 1, 2, true))?;
        a.push_event(&ev(20, 1, 2, false))?;
        a.push_event(&ev(30, 3, 0, false))?;
        let f = a.advance_to(1_000)?;
        assert_eq!(f.len(), 1);
        let fr = f.first().expect("activity frame");
        assert_eq!(fr.on_count, 2);
        assert_eq!(fr.off_count, 2);
        let pixel = |x: usize, y: usize| -> &[u8] {
            let index = (y * 4 + x) * 3;
            fr.rgb8_row_major
                .get(index..index + 3)
                .expect("pixel slice")
        };
        assert_eq!(pixel(1, 2), &[2_u8, 1, 1][..]);
        assert_eq!(pixel(3, 0), &[0_u8, 0, 1][..]);
        assert_eq!(pixel(0, 0), &[0_u8, 0, 0][..]);
        Ok(())
    }

    #[test]
    fn activity_plane_index_failure_is_typed() -> TestResult {
        let mut mapper = ActivityMapper::new(GEO, 1_000);
        mapper.on_plane.truncate(1);
        let error = mapper
            .push_event(&ev(0, 2, 0, true))
            .expect_err("truncated activity plane must fail");
        assert!(matches!(
            error,
            DspError::PixelIndexOutOfRange { index: 2, len: 1 }
        ));
        Ok(())
    }

    #[test]
    fn triggers_counted_in_rate() -> TestResult {
        let mut m = RateMeter::new(1_000_000);
        m.push_trigger(&TriggerEvent {
            t_sensor_us: 5,
            id: 0,
            rising: true,
        })?;
        m.push_trigger(&TriggerEvent {
            t_sensor_us: 9,
            id: 0,
            rising: false,
        })?;
        m.push_trigger(&TriggerEvent {
            t_sensor_us: 11,
            id: 0,
            rising: true,
        })?;
        let s = m.advance_to(1_000_000)?;
        assert_eq!(s.len(), 1);
        let sample = s.first().expect("rate sample");
        assert!((sample.trig_rising_hz - 2.0).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn space_time_window_expires_old_events_and_maps_axes() -> TestResult {
        let mut w = SpaceTimeWindow::new(1_000_000, 100);
        w.push(&ev(0, 1, 1, true));
        w.push(&ev(500_000, 2, 2, false));
        w.push(&ev(900_000, 3, 3, true));
        assert_eq!(w.len(), 3);
        w.push(&ev(1_200_000, 4, 4, true));
        assert_eq!(w.len(), 3, "only events older than the window expire");
        let pts = w.drain();
        assert_eq!(pts.len(), 3);
        let newest = pts.last().expect("newest window point");
        assert_eq!(newest.x_px, 4.0);
        assert!((newest.t_rel_ms - 700.0).abs() < 0.5);
        let oldest = pts.first().expect("oldest window point");
        assert_eq!(oldest.x_px, 2.0);
        assert_eq!(oldest.t_rel_ms, 0.0);
        assert!(pts.get(1).is_some_and(|point| point.polarity));
        Ok(())
    }

    #[test]
    fn space_time_window_capacity_drops_oldest() -> TestResult {
        let mut w = SpaceTimeWindow::new(10_000_000, 3);
        for i in 0..6u64 {
            w.push(&ev(i * 100, i as u16, 0, true));
        }
        assert_eq!(w.len(), 3);
        let pts = w.drain();
        assert_eq!(pts.first().map(|point| point.x_px as u64), Some(3));
        assert_eq!(pts.get(2).map(|point| point.x_px as u64), Some(5));
        Ok(())
    }

    #[test]
    fn empty_window_drains_to_nothing() {
        let w = SpaceTimeWindow::new(1_000, 10);
        assert!(w.is_empty());
        assert!(w.drain().is_empty());
    }
}
