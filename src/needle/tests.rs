use super::*;
use native_instruments::{
    AttributeId, BenchInstrumentsUpdate, InstrumentSetupState, InstrumentSnapshot, InstrumentValue,
    LvdtReading, ScopeAttribute, ScopeChannel, WaveformFunction, WavegenAttribute, WavegenPreset,
};
use std::error::Error;

fn measured(mean: f64, p2p: Option<f64>, ts: u64) -> LvdtReading {
    LvdtReading::Measured {
        mean_voltage_v: mean,
        peak_to_peak_voltage_v: p2p,
        measured_unix_ms: ts,
    }
}

fn calibrated() -> NeedleCalibration {
    build_calibration(
        ScopeChannel::Four,
        CalibrationDirection::AToBExtends,
        1.0,
        CapturedVoltage {
            mean_voltage_v: -0.5,
            measured_unix_ms: 1_000,
        },
        CapturedVoltage {
            mean_voltage_v: 0.5,
            measured_unix_ms: 2_000,
        },
        3_000,
    )
    .expect("calibration")
}

#[test]
fn two_point_calibration_fits_slope_and_zero_for_both_directions() {
    let forward = calibrated();
    assert!((forward.volts_per_mm - 1.0).abs() < 1e-12);
    assert!(forward.zero_voltage_v.abs() < 1e-12);
    assert!((forward.displacement_mm(0.25).expect("forward displacement") - 0.25).abs() < 1e-12);
    assert!(forward.provenance.contains(ScopeChannel::Four.label()));
    let reverse = build_calibration(
        ScopeChannel::One,
        CalibrationDirection::AToBRetracts,
        1.0,
        CapturedVoltage {
            mean_voltage_v: -0.5,
            measured_unix_ms: 1_000,
        },
        CapturedVoltage {
            mean_voltage_v: 0.5,
            measured_unix_ms: 2_000,
        },
        3_000,
    )
    .expect("reverse calibration");
    assert!((reverse.volts_per_mm + 1.0).abs() < 1e-12);
    assert!(reverse.zero_voltage_v.abs() < 1e-12);
    assert!((reverse.displacement_mm(0.25).expect("reverse displacement") + 0.25).abs() < 1e-12);
    assert!(reverse.provenance.contains(ScopeChannel::One.label()));
}

#[test]
fn calibration_rejects_invalid_points_and_slopes() {
    assert_eq!(
        parse_calibration_separation_mm(""),
        Err(NeedleCalibrationError::SeparationEmpty)
    );
    let not_number = parse_calibration_separation_mm("abc").expect_err("non-numeric separation");
    assert!(matches!(
        &not_number,
        NeedleCalibrationError::SeparationNotNumber { .. }
    ));
    assert!(not_number.source().is_some());
    assert_eq!(
        parse_calibration_separation_mm("0"),
        Err(NeedleCalibrationError::SeparationNotFinite)
    );
    assert_eq!(
        parse_calibration_separation_mm("-1"),
        Err(NeedleCalibrationError::SeparationNotFinite)
    );
    assert_eq!(parse_calibration_separation_mm("1.000"), Ok(1.0));
    assert_eq!(
        build_calibration(
            ScopeChannel::Four,
            CalibrationDirection::AToBExtends,
            0.0,
            CapturedVoltage {
                mean_voltage_v: -0.5,
                measured_unix_ms: 1
            },
            CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2
            },
            3,
        ),
        Err(NeedleCalibrationError::SeparationNotFinite)
    );
    assert_eq!(
        build_calibration(
            ScopeChannel::Four,
            CalibrationDirection::AToBExtends,
            1.0,
            CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 1
            },
            CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2
            },
            3,
        ),
        Err(NeedleCalibrationError::CalibrationSlopeInvalid)
    );
    assert_eq!(
        build_calibration(
            ScopeChannel::Four,
            CalibrationDirection::AToBExtends,
            1.0,
            CapturedVoltage {
                mean_voltage_v: f64::NAN,
                measured_unix_ms: 1
            },
            CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2
            },
            3,
        ),
        Err(NeedleCalibrationError::PointVoltageNotFinite {
            point: CalibrationPointLabel::A
        })
    );
    let bad = NeedleCalibration {
        zero_voltage_v: 0.0,
        volts_per_mm: 0.0,
        calibrated_unix_ms: 3,
        provenance: "fixture".into(),
    };
    assert_eq!(
        bad.validate(),
        Err(NeedleCalibrationError::CalibrationSlopeInvalid)
    );
    let bad_slope = NeedleCalibration {
        volts_per_mm: f64::INFINITY,
        ..calibrated()
    };
    assert_eq!(
        bad_slope.validate(),
        Err(NeedleCalibrationError::CalibrationSlopeInvalid)
    );
}

#[test]
fn soft_limits_default_to_two_mm_each_side_and_classify_proximity() {
    let limits = NeedleSoftLimits::default();
    assert_eq!(limits.min_mm, -2.0);
    assert_eq!(limits.max_mm, 2.0);
    assert_eq!(limits.validate(), Ok(()));
    assert_eq!(
        NeedleSoftLimits {
            min_mm: 0.5,
            max_mm: 2.0
        }
        .validate(),
        Err(NeedleCalibrationError::SoftLimitsMustBracketZero)
    );
    assert_eq!(limit_proximity(0.0, limits), LimitProximity::Safe);
    assert_eq!(limit_proximity(1.7, limits), LimitProximity::Approaching);
    assert_eq!(limit_proximity(2.0, limits), LimitProximity::Exceeded);
    assert_eq!(limit_proximity(-2.1, limits), LimitProximity::Exceeded);
    assert_eq!(limit_proximity(f64::NAN, limits), LimitProximity::Unknown);
}

#[test]
fn readback_extraction_uses_scpi_snapshot_and_labels_estimated_waveform() {
    let mut snapshot = InstrumentSnapshot::new();
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::Function),
        InstrumentValue::Text("SIN".into()),
    );
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
        InstrumentValue::F64(2.0),
    );
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
        InstrumentValue::F64(4.0),
    );
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
        InstrumentValue::F64(1.0),
    );
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
        InstrumentValue::F64(90.0),
    );
    snapshot.insert(
        AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
        InstrumentValue::Bool(true),
    );
    let readback = WavegenReadback::from_snapshot(&snapshot);
    assert!(readback.has_any_readback());
    assert_eq!(readback.function, Some(WaveformFunction::Sine));
    let waveform = AppliedWaveform::derive(&readback, &WavegenPreset::default());
    assert_eq!(waveform.source, WaveformSource::ScpiReadback);
    assert!(waveform.readback_complete);
    assert_eq!(waveform.output_on, Some(true));
    assert!((waveform.value_at_time_v(0.0) - 3.0).abs() < 1e-9);
    assert!((waveform.value_at_time_v(0.125) - 1.0).abs() < 1e-9);
    assert!((waveform.value_at_time_v(0.25) + 1.0).abs() < 1e-9);
    let fallback = AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default());
    assert_eq!(fallback.source, WaveformSource::SavedPreset);
    assert!(!fallback.readback_present);
    assert_eq!(fallback.output_on, None);
}

#[test]
fn scope_readback_preserves_ch4_settings_without_fabricating_trace_samples() {
    let mut snapshot = InstrumentSnapshot::new();
    snapshot.insert(
        AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
        InstrumentValue::Bool(true),
    );
    snapshot.insert(
        AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv),
        InstrumentValue::F64(0.2),
    );
    snapshot.insert(
        AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling),
        InstrumentValue::Text("DC".into()),
    );
    snapshot.insert(
        AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv),
        InstrumentValue::F64(0.5),
    );
    let readback = ScopeReadback::from_snapshot(&snapshot);
    assert!(readback.has_ch4_readback());
    assert_eq!(readback.ch4_display_on, Some(true));
    assert_eq!(readback.ch4_scale_v_per_div, Some(0.2));
    assert_eq!(readback.ch4_coupling.as_deref(), Some("DC"));
    assert_eq!(readback.timebase_s_per_div, Some(0.5));
    assert_eq!(
        plot_window_seconds(
            &AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default()),
            &readback
        ),
        5.0
    );
    assert!(!ScopeReadback::default().has_ch4_readback());
}

#[test]
fn history_is_bounded_and_deduplicates_measurements() {
    let mut history = LvdtHistory::default();
    assert!(history.push_reading(&measured(0.0, Some(0.1), 100)));
    assert!(!history.push_reading(&measured(0.0, Some(0.1), 100)));
    assert!(!history.push_reading(&LvdtReading::Unknown));
    for index in 0..(LVDT_HISTORY_CAPACITY as u64 + 40) {
        assert!(history.push_reading(&measured(index as f64 * 0.001, Some(0.1), 1_000 + index)));
    }
    assert_eq!(history.samples().len(), LVDT_HISTORY_CAPACITY);
    let oldest = history.samples().front().expect("oldest");
    assert_eq!(oldest.measured_unix_ms, 1_000 + 40);
    let latest = history.samples().back().expect("latest");
    assert_eq!(
        latest.measured_unix_ms,
        1_000 + LVDT_HISTORY_CAPACITY as u64 + 39
    );
}

#[test]
fn envelope_tracks_peak_extension_and_retraction() {
    let mut envelope = StrokeEnvelope::default();
    envelope.observe(0.2, Some(0.4));
    envelope.observe(-0.1, Some(0.8));
    assert_eq!(envelope.peak_extension_mm(), Some(0.4));
    assert_eq!(envelope.peak_retraction_mm(), Some(-0.5));
    assert!((envelope.peak_to_peak_mm().expect("peak to peak") - 0.9).abs() < 1e-12);
    assert!(StrokeRange::new(0.2, 0.4).is_none());
    assert!(StrokeRange::new(f64::NAN, 0.0).is_none());
    assert!(StrokeRange::new(0.4, 0.2).is_some());
    envelope.reset();
    assert_eq!(envelope.peak_extension_mm(), None);
    assert_eq!(envelope.peak_retraction_mm(), None);
    assert_eq!(envelope.peak_to_peak_mm(), None);
}

#[test]
fn motion_refuses_mm_travel_until_calibrated_and_uses_live_readings_after() {
    let waveform = AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default());
    let limits = NeedleSoftLimits::default();
    let uncalibrated = resolve_motion(
        &measured(0.25, Some(0.1), 1_000),
        None,
        limits,
        &waveform,
        1_500,
    );
    assert_eq!(uncalibrated.source(), MotionSource::Uncalibrated);
    assert!(!uncalibrated.has_mm_travel());
    assert_eq!(uncalibrated.center_mm(), 0.0);
    assert_eq!(uncalibrated.amplitude_mm(), 0.0);
    assert!(uncalibrated.live());
    assert!(!uncalibrated.stale());
    assert_eq!(uncalibrated.raw_mean_voltage_v(), Some(0.25));
    let calibration = calibrated();
    let measured_motion = resolve_motion(
        &measured(0.75, Some(0.5), 1_000),
        Some(&calibration),
        limits,
        &waveform,
        1_500,
    );
    assert_eq!(measured_motion.source(), MotionSource::MeasuredLvdt);
    assert!(measured_motion.live());
    assert!(measured_motion.measured());
    assert!((measured_motion.center_mm() - 0.75).abs() < 1e-9);
    assert!((measured_motion.amplitude_mm() - 0.25).abs() < 1e-9);
    let stale = resolve_motion(
        &measured(0.75, Some(0.5), 1_000),
        Some(&calibration),
        limits,
        &waveform,
        10_000,
    );
    assert!(!stale.live());
    assert!(stale.stale());
    assert_eq!(stale.amplitude_mm(), 0.0);
    let estimate = resolve_motion(
        &LvdtReading::Unknown,
        Some(&calibration),
        limits,
        &waveform,
        1_500,
    );
    assert_eq!(estimate.source(), MotionSource::AppliedWaveformEstimate);
    assert!(estimate.amplitude_mm() > 0.0);
    let failed = resolve_motion(
        &LvdtReading::Failed {
            message: "scope unavailable".into(),
            measured_unix_ms: 1_000,
        },
        Some(&calibration),
        limits,
        &waveform,
        1_500,
    );
    assert_eq!(failed.source(), MotionSource::Failed);
    assert!(!failed.has_mm_travel());
    assert_eq!(failed.raw_mean_voltage_v(), None);
}

#[test]
fn limit_proximity_combines_current_and_envelope() {
    let waveform = AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default());
    let calibration = calibrated();
    let limits = NeedleSoftLimits::default();
    let motion = resolve_motion(
        &measured(1.7, Some(0.4), 1_000),
        Some(&calibration),
        limits,
        &waveform,
        1_500,
    );
    let mut envelope = StrokeEnvelope::default();
    envelope.observe(motion.center_mm(), Some(motion.amplitude_mm() * 2.0));
    let current = needle_position_mm(&motion, &waveform, 0.0);
    assert_eq!(
        motion_limit_proximity(&motion, &envelope, limits, current),
        LimitProximity::Approaching
    );
    let over = resolve_motion(
        &measured(2.1, Some(0.0), 1_000),
        Some(&calibration),
        limits,
        &waveform,
        1_500,
    );
    let mut envelope = StrokeEnvelope::default();
    envelope.observe(over.center_mm(), Some(over.amplitude_mm() * 2.0));
    assert_eq!(
        motion_limit_proximity(&over, &envelope, limits, over.center_mm()),
        LimitProximity::Exceeded
    );
}

#[test]
fn lvdt_request_gate_limits_one_request_per_update_and_waits_for_reading() {
    let mut gate = LvdtRequestGate::default();
    let reading = LvdtReading::Unknown;
    let signature = BenchRequestSignature::from_update(&BenchInstrumentsUpdate::default());
    assert!(gate.observe(&reading, false));
    assert!(!gate.should_request(10, &signature));
    gate.observe(&reading, true);
    assert!(gate.should_request(10, &signature));
    gate.mark_requested(10, signature.clone(), Ok(()));
    assert!(matches!(&gate, LvdtRequestGate::Pending(_)));
    assert!(!gate.should_request(10, &signature));
    assert!(!gate.should_request(11, &signature));
    gate.observe(&measured(0.1, Some(0.2), 20), true);
    assert!(matches!(&gate, LvdtRequestGate::Ready(_)));
    assert!(gate.should_request(11, &signature));
    gate.mark_requested(
        11,
        signature.clone(),
        Err(LvdtRequestError::rejected("Apply Scope Settings first.")),
    );
    assert!(matches!(&gate, LvdtRequestGate::Failed(_)));
    assert_eq!(gate.last_error(), Some("Apply Scope Settings first."));
    assert!(!gate.should_request(11, &signature));
    assert!(!gate.should_request(12, &signature));
    let changed = BenchInstrumentsUpdate {
        scope_setup: InstrumentSetupState::Staged {
            applied_unix_ms: 10,
        },
        ..Default::default()
    };
    let changed_signature = BenchRequestSignature::from_update(&changed);
    assert!(gate.should_request(12, &changed_signature));
    gate.mark_manual_requested(Ok(()));
    assert!(matches!(&gate, LvdtRequestGate::Pending(_)));
    assert!(!gate.should_request(12, &changed_signature));
    let switched = changed_signature
        .clone()
        .with_selected_channel(ScopeChannel::Two);
    gate.reset_for_channel_change();
    assert!(matches!(&gate, LvdtRequestGate::Ready(_)));
    assert!(gate.should_request(12, &switched));
    assert_ne!(switched, changed_signature);
}

#[test]
fn lvdt_request_gate_reports_manual_and_inactive_failures_without_retrying() {
    let signature = BenchRequestSignature::from_update(&BenchInstrumentsUpdate::default());
    let mut inactive = LvdtRequestGate::default();
    inactive.mark_manual_requested(Err(LvdtRequestError::rejected("Paused")));
    assert_eq!(inactive.last_error(), Some("Paused"));
    assert!(!inactive.should_request(1, &signature));
    inactive.observe(&LvdtReading::Unknown, true);
    assert_eq!(inactive.last_error(), None);
    assert!(matches!(&inactive, LvdtRequestGate::Ready(_)));
    inactive.mark_manual_requested(Err(LvdtRequestError::rejected("Manual failure")));
    assert!(matches!(&inactive, LvdtRequestGate::Failed(_)));
    assert_eq!(inactive.last_error(), Some("Manual failure"));
    assert!(inactive.should_request(1, &signature));
    inactive.observe(&LvdtReading::Unknown, false);
    assert!(matches!(&inactive, LvdtRequestGate::Inactive(_)));
    assert_eq!(inactive.last_error(), Some("Manual failure"));
}

#[test]
fn travel_range_intersects_soft_limits_with_scope_readback_when_calibrated() {
    let soft = NeedleSoftLimits::default();
    let calibration = calibrated();
    let uncalibrated = NeedleTravelRange::derive(None, &ScopeReadback::default(), soft);
    assert!(!uncalibrated.calibrated);
    assert_eq!(uncalibrated.min_mm, -2.0);
    assert_eq!(uncalibrated.max_mm, 2.0);
    assert_eq!(uncalibrated.target_from_axis_fraction(0.5), None);
    let no_scope = NeedleTravelRange::derive(Some(&calibration), &ScopeReadback::default(), soft);
    assert!(no_scope.calibrated);
    assert!(!no_scope.scope_limited);
    assert_eq!(no_scope.min_mm, -2.0);
    assert_eq!(no_scope.max_mm, 2.0);
    assert_eq!(no_scope.scope_half_travel_mm, None);
    let scope = ScopeReadback {
        ch4_display_on: Some(true),
        ch4_scale_v_per_div: Some(0.2),
        ch4_coupling: Some("DC".into()),
        timebase_s_per_div: Some(0.5),
        ..Default::default()
    };
    let limited = NeedleTravelRange::derive(Some(&calibration), &scope, soft);
    assert!(limited.calibrated);
    assert!(limited.scope_limited);
    assert!((limited.scope_half_travel_mm.expect("scope half travel") - 0.8).abs() < 1e-12);
    assert!((limited.min_mm + 0.8).abs() < 1e-12);
    assert!((limited.max_mm - 0.8).abs() < 1e-12);
    let asymmetric = NeedleTravelRange::derive(
        Some(&calibration),
        &ScopeReadback {
            ch4_scale_v_per_div: Some(0.3),
            timebase_s_per_div: Some(0.5),
            ..Default::default()
        },
        NeedleSoftLimits {
            min_mm: -1.0,
            max_mm: 2.0,
        },
    );
    assert!(asymmetric.scope_limited);
    assert_eq!(asymmetric.min_mm, -1.0);
    assert!((asymmetric.max_mm - 1.2).abs() < 1e-12);
    let missing_timebase = NeedleTravelRange::derive(
        Some(&calibration),
        &ScopeReadback {
            ch4_scale_v_per_div: Some(0.2),
            ..Default::default()
        },
        soft,
    );
    assert!(!missing_timebase.scope_limited);
    assert_eq!(missing_timebase.min_mm, -2.0);
    assert_eq!(missing_timebase.max_mm, 2.0);
}

#[test]
fn drag_mapping_clamps_to_usable_range_and_inverts() {
    let soft = NeedleSoftLimits::default();
    let calibration = calibrated();
    let scope = ScopeReadback {
        ch4_scale_v_per_div: Some(0.2),
        timebase_s_per_div: Some(0.5),
        ..Default::default()
    };
    let range = NeedleTravelRange::derive(Some(&calibration), &scope, soft);
    assert_eq!(range.target_from_axis_fraction(0.0), Some(0.0));
    assert!(
        (range
            .target_from_axis_fraction(1.0)
            .expect("max axis target")
            - 0.8)
            .abs()
            < 1e-12
    );
    assert!(
        (range
            .target_from_axis_fraction(-1.0)
            .expect("min axis target")
            + 0.8)
            .abs()
            < 1e-12
    );
    assert!(
        (range
            .target_from_axis_fraction(2.5)
            .expect("clamped max target")
            - 0.8)
            .abs()
            < 1e-12
    );
    assert!(
        (range
            .target_from_axis_fraction(-2.5)
            .expect("clamped min target")
            + 0.8)
            .abs()
            < 1e-12
    );
    assert_eq!(range.target_from_axis_fraction(f64::NAN), None);
    assert_eq!(range.clamp_mm(5.0), 0.8);
    assert_eq!(range.clamp_mm(-5.0), -0.8);
    assert_eq!(range.clamp_mm(f64::NAN), 0.0);
    assert!((range.axis_fraction_for_mm(0.4) - 0.5).abs() < 1e-12);
    assert!((range.axis_fraction_for_mm(-0.4) + 0.5).abs() < 1e-12);
    assert_eq!(range.axis_fraction_for_mm(4.0), 1.0);
}

#[test]
fn calibration_point_clamp_keeps_points_distinct_and_calibration_provenance_matches_channel() {
    let range =
        NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default());
    assert_eq!(range.clamp_point_mm(-0.5, None), -0.5);
    assert!(
        (range.clamp_point_mm(-0.5, Some(-0.5)) - (-0.5 + MIN_CALIBRATION_SEPARATION_MM)).abs()
            < 1e-12
    );
    assert_eq!(range.clamp_point_mm(3.0, None), 2.0);
    let calibration = build_calibration_from_points(
        ScopeChannel::Two,
        CalibrationPoint {
            position_mm: -0.4,
            voltage_v: -0.4,
            captured_unix_ms: 1_000,
        },
        CalibrationPoint {
            position_mm: 0.6,
            voltage_v: 0.6,
            captured_unix_ms: 2_000,
        },
        3_000,
    )
    .expect("point calibration");
    assert!((calibration.volts_per_mm - 1.0).abs() < 1e-12);
    assert!(calibration.zero_voltage_v.abs() < 1e-12);
    assert!(calibration.provenance.contains("CH2"));
    assert_eq!(
        calibration_direction_for_positions(-0.5, 0.5),
        CalibrationDirection::AToBExtends
    );
    assert_eq!(
        calibration_direction_for_positions(0.5, -0.5),
        CalibrationDirection::AToBRetracts
    );
}
