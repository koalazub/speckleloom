use native_instruments::{BenchInstrumentsUpdate, LvdtReading, ScopeChannel};

use crate::needle_model::{
    BenchRequestSignature, CalibrationDirection, CalibrationPoint, CapturedVoltage,
    DEFAULT_CALIBRATION_SEPARATION_MM, LvdtHistory, LvdtRequestError, LvdtRequestGate,
    MIN_CALIBRATION_SEPARATION_MM, NeedleCalibration, NeedleCalibrationError, NeedleTravelRange,
    StrokeEnvelope, build_calibration, build_calibration_from_points,
    calibration_direction_for_positions, lvdt_reading_token,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NeedleNoticeTone {
    Info,
    Warning,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NeedleNotice {
    pub tone: NeedleNoticeTone,
    pub message: String,
}

impl NeedleNotice {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            tone: NeedleNoticeTone::Info,
            message: message.into(),
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            tone: NeedleNoticeTone::Warning,
            message: message.into(),
        }
    }

    pub fn danger(message: impl Into<String>) -> Self {
        Self {
            tone: NeedleNoticeTone::Danger,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureSlot {
    A,
    B,
}

impl CaptureSlot {
    fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NeedleGesture {
    #[default]
    Idle,
    TargetDrag,
    CalibrationDrag(CaptureSlot),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NeedleAction {
    ToggleExploded,
    SelectChannel(ScopeChannel),
    ClearPoints,
    ManualRequest(Result<(), LvdtRequestError>),
    SetNotice(NeedleNotice),
    SetSeparationMm(f64),
    SyncTargetRange(NeedleTravelRange),
    SetTargetMm {
        mm: f64,
        range: NeedleTravelRange,
    },
    BeginTargetDrag {
        axis_fraction: f64,
        range: NeedleTravelRange,
    },
    UpdateTargetDrag {
        axis_fraction: f64,
        range: NeedleTravelRange,
    },
    FinishTargetDrag,
    NudgeTarget {
        delta_mm: f64,
        range: NeedleTravelRange,
    },
    BeginCalibrationDrag {
        slot: CaptureSlot,
        position_mm: f64,
        live: Option<CapturedVoltage>,
        range: NeedleTravelRange,
    },
    UpdateCalibrationDrag {
        slot: CaptureSlot,
        position_mm: f64,
        live: Option<CapturedVoltage>,
        range: NeedleTravelRange,
    },
    FinishCalibrationDrag,
    BeginSeparationEdit,
    EndSeparationEdit,
}

#[derive(Clone)]
struct ObservedReading {
    channel: ScopeChannel,
    reading: LvdtReading,
}

pub(crate) struct NeedleState {
    exploded: bool,
    selected_channel: ScopeChannel,
    history: LvdtHistory,
    envelope: StrokeEnvelope,
    calibration_identity: Option<(u64, u64)>,
    last_observed: Option<ObservedReading>,
    capture_a: Option<CalibrationPoint>,
    capture_b: Option<CalibrationPoint>,
    direction: CalibrationDirection,
    separation_mm: f64,
    gesture: NeedleGesture,
    target_mm: f64,
    notice: Option<NeedleNotice>,
    request_gate: LvdtRequestGate,
}

impl Default for NeedleState {
    fn default() -> Self {
        Self {
            exploded: false,
            selected_channel: ScopeChannel::default(),
            history: LvdtHistory::default(),
            envelope: StrokeEnvelope::default(),
            calibration_identity: None,
            last_observed: None,
            capture_a: None,
            capture_b: None,
            direction: CalibrationDirection::default(),
            separation_mm: DEFAULT_CALIBRATION_SEPARATION_MM,
            gesture: NeedleGesture::Idle,
            target_mm: 0.0,
            notice: None,
            request_gate: LvdtRequestGate::default(),
        }
    }
}

impl NeedleState {
    pub(crate) fn apply(&mut self, action: NeedleAction) -> bool {
        match action {
            NeedleAction::ToggleExploded => {
                self.toggle_exploded();
                true
            }
            NeedleAction::SelectChannel(channel) => self.select_channel(channel),
            NeedleAction::ClearPoints => {
                self.clear_points();
                true
            }
            NeedleAction::ManualRequest(result) => {
                self.manual_request(result);
                true
            }
            NeedleAction::SetNotice(notice) => {
                self.set_notice(notice);
                true
            }
            NeedleAction::SetSeparationMm(separation_mm) => {
                self.set_separation_mm(separation_mm);
                true
            }
            NeedleAction::SyncTargetRange(range) => {
                self.sync_target_range(&range);
                true
            }
            NeedleAction::SetTargetMm { mm, range } => self.set_target_mm(mm, &range),
            NeedleAction::BeginTargetDrag {
                axis_fraction,
                range,
            } => self.begin_target_drag(axis_fraction, &range),
            NeedleAction::UpdateTargetDrag {
                axis_fraction,
                range,
            } => self.update_target_drag(axis_fraction, &range),
            NeedleAction::FinishTargetDrag => {
                let changed = self.target_dragging();
                self.finish_target_drag();
                changed
            }
            NeedleAction::NudgeTarget { delta_mm, range } => self.nudge_target(delta_mm, &range),
            NeedleAction::BeginCalibrationDrag {
                slot,
                position_mm,
                live,
                range,
            } => self.begin_calibration_drag(slot, position_mm, live, &range),
            NeedleAction::UpdateCalibrationDrag {
                slot,
                position_mm,
                live,
                range,
            } => self.update_calibration_drag(slot, position_mm, live, &range),
            NeedleAction::FinishCalibrationDrag => {
                let changed = matches!(self.gesture, NeedleGesture::CalibrationDrag(_));
                self.finish_calibration_drag();
                changed
            }
            NeedleAction::BeginSeparationEdit | NeedleAction::EndSeparationEdit => false,
        }
    }

    pub(crate) fn toggle_exploded(&mut self) {
        self.exploded = !self.exploded;
    }

    pub(crate) fn is_exploded(&self) -> bool {
        self.exploded
    }

    fn reset_reading_state(&mut self) {
        self.history.clear();
        self.envelope.reset();
        self.calibration_identity = None;
        self.last_observed = None;
        self.capture_a = None;
        self.capture_b = None;
        self.gesture = NeedleGesture::Idle;
        self.request_gate.reset_for_channel_change();
    }

    pub(crate) fn adopt_selected_channel(&mut self, channel: ScopeChannel) -> bool {
        if self.selected_channel != channel {
            self.selected_channel = channel;
            self.reset_reading_state();
            true
        } else {
            false
        }
    }

    pub(crate) fn select_channel(&mut self, channel: ScopeChannel) -> bool {
        if self.selected_channel == channel {
            return false;
        }
        self.selected_channel = channel;
        self.reset_reading_state();
        self.notice = Some(NeedleNotice::info(format!(
            "{} selected. Waiting for a fresh reading.",
            channel.label()
        )));
        true
    }

    pub(crate) fn notice(&self) -> Option<NeedleNotice> {
        self.notice.clone()
    }

    pub(crate) fn observe_bench(
        &mut self,
        bench: &BenchInstrumentsUpdate,
        calibration: Option<&NeedleCalibration>,
        active: bool,
    ) {
        let channel_matches = bench.lvdt_channel == self.selected_channel;
        let effective_reading = if channel_matches {
            &bench.lvdt
        } else {
            &LvdtReading::Unknown
        };
        let token = (bench.lvdt_channel, lvdt_reading_token(effective_reading));
        let previous_token = self
            .last_observed
            .as_ref()
            .map(|observed| (observed.channel, lvdt_reading_token(&observed.reading)));
        let new_reading = previous_token != Some(token);
        self.request_gate.observe(effective_reading, active);
        if new_reading {
            self.last_observed = Some(ObservedReading {
                channel: bench.lvdt_channel,
                reading: effective_reading.clone(),
            });
        }
        if channel_matches {
            let drag_slot = self.calibration_drag_slot();
            if let Some(slot) = drag_slot
                && let LvdtReading::Measured {
                    mean_voltage_v,
                    measured_unix_ms,
                    ..
                } = effective_reading
                && mean_voltage_v.is_finite()
            {
                match slot {
                    CaptureSlot::A => {
                        if let Some(point) = self.capture_a.as_mut() {
                            point.voltage_v = *mean_voltage_v;
                            point.captured_unix_ms = *measured_unix_ms;
                        }
                    }
                    CaptureSlot::B => {
                        if let Some(point) = self.capture_b.as_mut() {
                            point.voltage_v = *mean_voltage_v;
                            point.captured_unix_ms = *measured_unix_ms;
                        }
                    }
                }
            }
            self.history.push_reading(effective_reading);
        }
        let valid_calibration = match calibration {
            Some(calibration) => match calibration.validate() {
                Ok(()) => Some(calibration),
                Err(error) => {
                    self.notice = Some(NeedleNotice::warning(error.to_string()));
                    None
                }
            },
            None => None,
        };
        let identity = valid_calibration.map(|calibration| {
            (
                calibration.zero_voltage_v.to_bits(),
                calibration.volts_per_mm.to_bits(),
            )
        });
        if self.calibration_identity != identity {
            self.calibration_identity = identity;
            self.envelope.reset();
        }
        if let (
            true,
            Some(calibration),
            LvdtReading::Measured {
                mean_voltage_v,
                peak_to_peak_voltage_v,
                ..
            },
        ) = (channel_matches, valid_calibration, effective_reading)
        {
            match calibration.displacement_mm(*mean_voltage_v) {
                Ok(center_mm) => {
                    let peak_to_peak_mm = match peak_to_peak_voltage_v {
                        Some(value) => match calibration.peak_to_peak_mm(*value) {
                            Ok(mm) => Some(mm),
                            Err(error) => {
                                self.notice = Some(NeedleNotice::warning(error.to_string()));
                                None
                            }
                        },
                        None => None,
                    };
                    self.envelope.observe(center_mm, peak_to_peak_mm);
                }
                Err(error) => {
                    self.notice = Some(NeedleNotice::warning(error.to_string()));
                }
            }
        }
    }

    pub(crate) fn should_request_lvdt(
        &self,
        bench_updated_unix_ms: u64,
        signature: &BenchRequestSignature,
    ) -> bool {
        let effective = signature
            .clone()
            .with_selected_channel(self.selected_channel);
        self.request_gate
            .should_request(bench_updated_unix_ms, &effective)
    }

    pub(crate) fn record_lvdt_request(
        &mut self,
        bench_updated_unix_ms: u64,
        signature: BenchRequestSignature,
        result: Result<(), LvdtRequestError>,
    ) {
        let effective = signature.with_selected_channel(self.selected_channel);
        self.request_gate
            .mark_requested(bench_updated_unix_ms, effective, result);
    }

    pub(crate) fn manual_request(&mut self, result: Result<(), LvdtRequestError>) {
        self.request_gate.mark_manual_requested(result);
        let channel = self.selected_channel.label();
        match self.request_gate.last_error() {
            Some(error) => self.notice = Some(NeedleNotice::danger(error.to_owned())),
            None => {
                self.notice = Some(NeedleNotice::info(format!(
                    "{channel} measurement requested."
                )))
            }
        }
    }

    pub(crate) fn request_error(&self) -> Option<&str> {
        self.request_gate.last_error()
    }

    fn cancel_target_drag(&mut self) {
        if self.gesture == NeedleGesture::TargetDrag {
            self.gesture = NeedleGesture::Idle;
        }
    }

    pub(crate) fn clear_points(&mut self) {
        self.capture_a = None;
        self.capture_b = None;
        if matches!(self.gesture, NeedleGesture::CalibrationDrag(_)) {
            self.gesture = NeedleGesture::Idle;
        }
    }

    pub(crate) fn draft_calibration(
        &self,
        calibrated_unix_ms: u64,
    ) -> Result<NeedleCalibration, NeedleCalibrationError> {
        let channel = self.selected_channel;
        let point_a = self
            .capture_a
            .ok_or(NeedleCalibrationError::PointAMissing { channel })?;
        let point_b = self
            .capture_b
            .ok_or(NeedleCalibrationError::PointBMissing { channel })?;
        let calibrated_unix_ms = calibrated_unix_ms.max(1);
        let (a_mm, b_mm) = self.direction.positions_mm(self.separation_mm)?;
        let symmetric = (a_mm - point_a.position_mm).abs() < 1e-9
            && (b_mm - point_b.position_mm).abs() < 1e-9
            && ((point_b.position_mm - point_a.position_mm).abs() - self.separation_mm).abs()
                < 1e-9;
        if symmetric {
            build_calibration(
                channel,
                self.direction,
                self.separation_mm,
                CapturedVoltage {
                    mean_voltage_v: point_a.voltage_v,
                    measured_unix_ms: point_a.captured_unix_ms,
                },
                CapturedVoltage {
                    mean_voltage_v: point_b.voltage_v,
                    measured_unix_ms: point_b.captured_unix_ms,
                },
                calibrated_unix_ms,
            )
        } else {
            build_calibration_from_points(channel, point_a, point_b, calibrated_unix_ms)
        }
    }

    fn last_reading_matches(&self, measured_unix_ms: u64) -> bool {
        match self
            .last_observed
            .as_ref()
            .map(|observed| &observed.reading)
        {
            Some(LvdtReading::Measured {
                measured_unix_ms: last_ms,
                ..
            }) => *last_ms == measured_unix_ms,
            _ => false,
        }
    }

    pub(crate) fn place_calibration_point(
        &mut self,
        slot: CaptureSlot,
        position_mm: f64,
        live: Option<CapturedVoltage>,
        range: &NeedleTravelRange,
    ) -> bool {
        let channel = self.selected_channel.label();
        let Some(live) = live.filter(|live| live.mean_voltage_v.is_finite()) else {
            self.notice = Some(NeedleNotice::warning(format!(
                "No live {channel} reading. Click Read {channel}, then drag point {}.",
                slot.label()
            )));
            return false;
        };
        if !self.last_reading_matches(live.measured_unix_ms) {
            self.notice = Some(NeedleNotice::warning(format!(
                "No live {channel} reading. Click Read {channel}, then drag point {}.",
                slot.label()
            )));
            return false;
        }
        let other_position = match slot {
            CaptureSlot::A => self.capture_b.map(|point| point.position_mm),
            CaptureSlot::B => self.capture_a.map(|point| point.position_mm),
        };
        let position_mm = range.clamp_point_mm(position_mm, other_position);
        let point = CalibrationPoint {
            position_mm,
            voltage_v: live.mean_voltage_v,
            captured_unix_ms: live.measured_unix_ms,
        };
        match slot {
            CaptureSlot::A => self.capture_a = Some(point),
            CaptureSlot::B => self.capture_b = Some(point),
        }
        self.update_direction_from_points();
        self.notice = Some(NeedleNotice::info(format!(
            "Point {} at {:.6} V at {:.3} mm.",
            slot.label(),
            point.voltage_v,
            point.position_mm
        )));
        true
    }

    pub(crate) fn begin_calibration_drag(
        &mut self,
        slot: CaptureSlot,
        position_mm: f64,
        live: Option<CapturedVoltage>,
        range: &NeedleTravelRange,
    ) -> bool {
        if !self.place_calibration_point(slot, position_mm, live, range) {
            return false;
        }
        self.gesture = NeedleGesture::CalibrationDrag(slot);
        true
    }

    pub(crate) fn update_calibration_drag(
        &mut self,
        slot: CaptureSlot,
        position_mm: f64,
        live: Option<CapturedVoltage>,
        range: &NeedleTravelRange,
    ) -> bool {
        if self.calibration_drag_slot() != Some(slot) {
            return false;
        }
        self.place_calibration_point(slot, position_mm, live, range)
    }

    pub(crate) fn finish_calibration_drag(&mut self) {
        if matches!(self.gesture, NeedleGesture::CalibrationDrag(_)) {
            self.gesture = NeedleGesture::Idle;
        }
    }

    pub(crate) fn calibration_drag_slot(&self) -> Option<CaptureSlot> {
        match self.gesture {
            NeedleGesture::CalibrationDrag(slot) => Some(slot),
            NeedleGesture::Idle | NeedleGesture::TargetDrag => None,
        }
    }

    fn update_direction_from_points(&mut self) {
        if let (Some(a), Some(b)) = (self.capture_a, self.capture_b) {
            let delta = b.position_mm - a.position_mm;
            if delta.abs() >= MIN_CALIBRATION_SEPARATION_MM {
                self.separation_mm = delta.abs();
                self.direction = calibration_direction_for_positions(a.position_mm, b.position_mm);
            }
        }
    }

    pub(crate) fn set_separation_mm(&mut self, separation_mm: f64) {
        match self.direction.positions_mm(separation_mm) {
            Ok((a_mm, b_mm)) => {
                self.separation_mm = separation_mm;
                if let Some(point) = self.capture_a.as_mut() {
                    point.position_mm = a_mm;
                }
                if let Some(point) = self.capture_b.as_mut() {
                    point.position_mm = b_mm;
                }
            }
            Err(error) => {
                self.notice = Some(NeedleNotice::warning(error.to_string()));
            }
        }
    }

    pub(crate) fn sync_target_range(&mut self, range: &NeedleTravelRange) {
        if range.calibrated {
            self.target_mm = range.clamp_mm(self.target_mm);
        } else {
            self.target_mm = 0.0;
            self.cancel_target_drag();
        }
    }

    pub(crate) fn set_target_mm(&mut self, mm: f64, range: &NeedleTravelRange) -> bool {
        if !range.calibrated {
            self.target_mm = 0.0;
            self.cancel_target_drag();
            return false;
        }
        self.target_mm = range.clamp_mm(mm);
        true
    }

    pub(crate) fn begin_target_drag(
        &mut self,
        axis_fraction: f64,
        range: &NeedleTravelRange,
    ) -> bool {
        let Some(mm) = range.target_from_axis_fraction(axis_fraction) else {
            self.cancel_target_drag();
            return false;
        };
        self.target_mm = mm;
        self.gesture = NeedleGesture::TargetDrag;
        true
    }

    pub(crate) fn update_target_drag(
        &mut self,
        axis_fraction: f64,
        range: &NeedleTravelRange,
    ) -> bool {
        if self.gesture != NeedleGesture::TargetDrag {
            return false;
        }
        let Some(mm) = range.target_from_axis_fraction(axis_fraction) else {
            return false;
        };
        self.target_mm = mm;
        true
    }

    pub(crate) fn finish_target_drag(&mut self) {
        self.cancel_target_drag();
    }

    pub(crate) fn nudge_target(&mut self, delta_mm: f64, range: &NeedleTravelRange) -> bool {
        if !range.calibrated {
            return false;
        }
        self.target_mm = range.clamp_mm(self.target_mm + delta_mm);
        true
    }

    pub(crate) fn target_mm(&self) -> f64 {
        self.target_mm
    }

    pub(crate) fn target_dragging(&self) -> bool {
        self.gesture == NeedleGesture::TargetDrag
    }

    pub(crate) fn set_notice(&mut self, notice: NeedleNotice) {
        self.notice = Some(notice);
    }

    pub(crate) fn history(&self) -> &LvdtHistory {
        &self.history
    }

    pub(crate) fn envelope(&self) -> StrokeEnvelope {
        self.envelope
    }

    pub(crate) fn capture_a(&self) -> Option<CalibrationPoint> {
        self.capture_a
    }

    pub(crate) fn capture_b(&self) -> Option<CalibrationPoint> {
        self.capture_b
    }

    pub(crate) fn direction(&self) -> CalibrationDirection {
        self.direction
    }

    pub(crate) fn separation_mm(&self) -> f64 {
        self.separation_mm
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::needle_model::{NeedleSoftLimits, ScopeReadback};
    use native_instruments::{BenchInstrumentsUpdate, LvdtReading};

    fn calibration() -> NeedleCalibration {
        NeedleCalibration {
            zero_voltage_v: 0.0,
            volts_per_mm: 1.0,
            calibrated_unix_ms: 1_000,
            provenance: "fixture".into(),
        }
    }

    #[test]
    fn exploded_toggle_flips_state_and_preserves_calibration_capture() {
        let mut state = NeedleState::default();
        assert!(!state.is_exploded());
        let bench = BenchInstrumentsUpdate {
            lvdt: LvdtReading::Measured {
                mean_voltage_v: 0.25,
                peak_to_peak_voltage_v: Some(0.5),
                measured_unix_ms: 2_000,
            },
            ..Default::default()
        };
        let calibration = calibration();
        let range = NeedleTravelRange::derive(
            Some(&calibration),
            &ScopeReadback::default(),
            NeedleSoftLimits::default(),
        );
        state.observe_bench(&bench, Some(&calibration), true);
        assert!(state.place_calibration_point(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: 0.25,
                measured_unix_ms: 2_000,
            }),
            &range,
        ));
        assert!(state.capture_a().is_some());
        state.toggle_exploded();
        assert!(state.is_exploded());
        assert!(state.capture_a().is_some());
        state.toggle_exploded();
        assert!(!state.is_exploded());
    }

    #[test]
    fn observe_bench_bounds_history_and_tracks_peak_envelope() {
        let mut state = NeedleState::default();
        let calibration = calibration();
        let mut bench = BenchInstrumentsUpdate::default();
        for index in 0..320_u64 {
            bench.lvdt = LvdtReading::Measured {
                mean_voltage_v: if index % 2 == 0 { 0.4 } else { -0.4 },
                peak_to_peak_voltage_v: Some(0.2),
                measured_unix_ms: 1_000 + index,
            };
            state.observe_bench(&bench, Some(&calibration), true);
        }
        assert_eq!(
            state.history().samples().len(),
            crate::needle_model::LVDT_HISTORY_CAPACITY
        );
        let envelope = state.envelope();
        assert!(envelope.peak_extension_mm().expect("peak extension") >= 0.5);
        assert!(envelope.peak_retraction_mm().expect("peak retraction") <= -0.5);
    }

    #[test]
    fn calibration_draft_requires_both_points_and_reports_request_errors() {
        let mut state = NeedleState::default();
        assert_eq!(
            state.draft_calibration(10),
            Err(NeedleCalibrationError::PointAMissing {
                channel: ScopeChannel::Four
            })
        );
        let mut bench = BenchInstrumentsUpdate {
            lvdt: LvdtReading::Measured {
                mean_voltage_v: -0.5,
                peak_to_peak_voltage_v: None,
                measured_unix_ms: 1_000,
            },
            ..Default::default()
        };
        let range =
            NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default());
        state.observe_bench(&bench, None, true);
        assert!(state.place_calibration_point(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: -0.5,
                measured_unix_ms: 1_000,
            }),
            &range,
        ));
        bench.lvdt = LvdtReading::Measured {
            mean_voltage_v: 0.5,
            peak_to_peak_voltage_v: None,
            measured_unix_ms: 2_000,
        };
        state.observe_bench(&bench, None, true);
        assert!(state.place_calibration_point(
            CaptureSlot::B,
            0.5,
            Some(CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2_000,
            }),
            &range,
        ));
        let draft = state.draft_calibration(3_000).expect("draft calibration");
        assert!((draft.volts_per_mm - 1.0).abs() < 1e-9);
        assert!(draft.zero_voltage_v.abs() < 1e-9);
        state.manual_request(Err(LvdtRequestError::rejected(
            "Apply Scope Settings first.",
        )));
        assert_eq!(state.request_error(), Some("Apply Scope Settings first."));
        state.set_separation_mm(2.0);
        assert_eq!(state.separation_mm(), 2.0);
        state.clear_points();
        assert!(state.capture_a().is_none());
    }

    #[test]
    fn channel_switch_clears_stale_reading_and_changes_request_signature() {
        let mut state = NeedleState::default();
        assert_eq!(state.selected_channel, ScopeChannel::Four);
        state.manual_request(Ok(()));
        assert!(
            state
                .notice()
                .as_ref()
                .expect("manual request notice")
                .message
                .contains(ScopeChannel::Four.label())
        );
        let mut bench = BenchInstrumentsUpdate {
            lvdt_channel: ScopeChannel::Four,
            lvdt: LvdtReading::Measured {
                mean_voltage_v: 0.25,
                peak_to_peak_voltage_v: Some(0.5),
                measured_unix_ms: 1_000,
            },
            updated_unix_ms: 10,
            ..Default::default()
        };
        state.observe_bench(&bench, None, true);
        let range =
            NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default());
        assert!(state.place_calibration_point(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: 0.25,
                measured_unix_ms: 1_000,
            }),
            &range,
        ));
        assert_eq!(state.history().samples().len(), 1);
        let signature_before = BenchRequestSignature::from_update(&bench);
        state.select_channel(ScopeChannel::Two);
        assert_eq!(state.selected_channel, ScopeChannel::Two);
        assert_eq!(state.history().samples().len(), 0);
        assert!(state.capture_a().is_none());
        let signature_after = BenchRequestSignature::from_update(&bench);
        assert!(state.should_request_lvdt(bench.updated_unix_ms, &signature_after));
        assert_ne!(
            signature_before,
            signature_after.with_selected_channel(ScopeChannel::Two)
        );
        state.observe_bench(&bench, None, true);
        assert_eq!(state.history().samples().len(), 0);
        assert!(!state.place_calibration_point(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: 0.25,
                measured_unix_ms: 1_000,
            }),
            &range,
        ));
        bench.lvdt_channel = ScopeChannel::Two;
        bench.lvdt = LvdtReading::Measured {
            mean_voltage_v: -0.4,
            peak_to_peak_voltage_v: None,
            measured_unix_ms: 2_000,
        };
        state.observe_bench(&bench, None, true);
        assert_eq!(state.history().samples().len(), 1);
        assert!(state.place_calibration_point(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: -0.4,
                measured_unix_ms: 2_000,
            }),
            &range,
        ));
    }

    #[test]
    fn target_drag_clamps_to_usable_range_and_locks_without_calibration() {
        let mut state = NeedleState::default();
        let soft = NeedleSoftLimits::default();
        let locked_range = NeedleTravelRange::derive(None, &ScopeReadback::default(), soft);
        assert!(!state.begin_target_drag(0.5, &locked_range));
        assert_eq!(state.target_mm(), 0.0);
        let calibration = calibration();
        let range = NeedleTravelRange::derive(Some(&calibration), &ScopeReadback::default(), soft);
        assert!(state.begin_target_drag(0.5, &range));
        assert!(state.target_dragging());
        assert!((state.target_mm() - 1.0).abs() < 1e-12);
        assert!(state.update_target_drag(3.0, &range));
        assert!((state.target_mm() - 2.0).abs() < 1e-12);
        assert!(state.update_target_drag(-3.0, &range));
        assert!((state.target_mm() + 2.0).abs() < 1e-12);
        state.finish_target_drag();
        assert!(!state.target_dragging());
        assert!(state.nudge_target(0.05, &range));
        assert!((state.target_mm() + 1.95).abs() < 1e-12);
        assert!(state.set_target_mm(0.25, &range));
        assert!((state.target_mm() - 0.25).abs() < 1e-12);
        let scope = ScopeReadback {
            ch4_scale_v_per_div: Some(0.2),
            timebase_s_per_div: Some(0.5),
            ..Default::default()
        };
        let tighter = NeedleTravelRange::derive(Some(&calibration), &scope, soft);
        state.sync_target_range(&tighter);
        assert!((state.target_mm() - 0.25).abs() < 1e-12);
        assert!(state.set_target_mm(1.2, &tighter));
        assert!((state.target_mm() - 0.8).abs() < 1e-12);
        state.sync_target_range(&locked_range);
        assert_eq!(state.target_mm(), 0.0);
    }

    #[test]
    fn calibration_drag_sets_exact_points_and_separation_edit_repositions_them() {
        let mut state = NeedleState::default();
        let range =
            NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default());
        let mut bench = BenchInstrumentsUpdate {
            lvdt_channel: ScopeChannel::Four,
            lvdt: LvdtReading::Measured {
                mean_voltage_v: -0.5,
                peak_to_peak_voltage_v: None,
                measured_unix_ms: 1_000,
            },
            ..Default::default()
        };
        state.observe_bench(&bench, None, true);
        assert!(!state.begin_calibration_drag(CaptureSlot::A, -0.5, None, &range));
        assert!(state.begin_calibration_drag(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: -0.5,
                measured_unix_ms: 1_000,
            }),
            &range,
        ));
        bench.lvdt = LvdtReading::Measured {
            mean_voltage_v: -0.5,
            peak_to_peak_voltage_v: None,
            measured_unix_ms: 1_500,
        };
        state.observe_bench(&bench, None, true);
        assert!(state.update_calibration_drag(
            CaptureSlot::A,
            -0.5,
            Some(CapturedVoltage {
                mean_voltage_v: -0.5,
                measured_unix_ms: 1_500,
            }),
            &range,
        ));
        state.finish_calibration_drag();
        assert_eq!(state.calibration_drag_slot(), None);
        bench.lvdt = LvdtReading::Measured {
            mean_voltage_v: 0.5,
            peak_to_peak_voltage_v: None,
            measured_unix_ms: 2_000,
        };
        state.observe_bench(&bench, None, true);
        assert!(state.begin_calibration_drag(
            CaptureSlot::B,
            0.5,
            Some(CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2_000,
            }),
            &range,
        ));
        state.finish_calibration_drag();
        let draft = state.draft_calibration(3_000).expect("point draft");
        assert!((draft.volts_per_mm - 1.0).abs() < 1e-12);
        assert!(draft.zero_voltage_v.abs() < 1e-12);
        assert!(draft.provenance.contains(ScopeChannel::Four.label()));
        assert_eq!(state.direction(), CalibrationDirection::AToBExtends);
        state.set_separation_mm(2.0);
        assert_eq!(state.separation_mm(), 2.0);
        let point_a = state.capture_a().expect("point A");
        let point_b = state.capture_b().expect("point B");
        assert!((point_a.position_mm + 1.0).abs() < 1e-12);
        assert!((point_b.position_mm - 1.0).abs() < 1e-12);
        let draft = state.draft_calibration(3_000).expect("symmetric draft");
        assert!((draft.volts_per_mm - 0.5).abs() < 1e-12);
    }

    #[test]
    fn typed_actions_route_through_the_single_state_owner() {
        let mut state = NeedleState::default();
        assert!(state.apply(NeedleAction::ToggleExploded));
        assert!(state.is_exploded());
        assert!(state.apply(NeedleAction::SelectChannel(ScopeChannel::Two)));
        assert_eq!(state.selected_channel, ScopeChannel::Two);
        assert!(
            state
                .notice()
                .is_some_and(|notice| notice.message.contains("CH2 selected"))
        );
        assert!(!state.apply(NeedleAction::SelectChannel(ScopeChannel::Two)));
        state.apply(NeedleAction::SetSeparationMm(2.0));
        assert_eq!(state.separation_mm(), 2.0);
        state.apply(NeedleAction::SetNotice(NeedleNotice::info("Ready")));
        assert_eq!(
            state.notice().map(|notice| notice.message),
            Some("Ready".to_owned())
        );
    }

    #[test]
    fn gesture_enum_owns_calibration_and_target_drag_exclusively() {
        let mut state = NeedleState::default();
        let calibration = calibration();
        let range = NeedleTravelRange::derive(
            Some(&calibration),
            &ScopeReadback::default(),
            NeedleSoftLimits::default(),
        );
        assert_eq!(state.target_mm(), 0.0);
        assert!(state.begin_target_drag(0.0, &range));
        assert!(state.target_dragging());
        assert_eq!(state.calibration_drag_slot(), None);
        state.finish_target_drag();
        assert!(!state.target_dragging());
        assert_eq!(state.gesture, NeedleGesture::Idle);
    }
}
