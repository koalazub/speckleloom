use std::{path::Path, time::Duration};

use anyhow::{Context, anyhow};
use native_raw_evt3::{
    HostReceipt, ManifestEntry, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Spec, RawEvt3Writer,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};
use native_stream_types::{
    EVK4_HOT_PIXEL_PROFILE, HotPixelDetectionProfile, HotPixelProfile, NativeEvent,
    PixelMaskEncoding, PixelMaskProfile,
};
use prophesee_events::calibration::{
    CALIBRATION_PHASE_COUNT_KEY, CALIBRATION_PHASE_KEY_PREFIX, CalibrationAnalysisError,
    CalibrationMarkerError, CalibrationPhase, CalibrationPhaseKind, analyze_calibration_container,
};

const CREATED_NS: u64 = 1_700_000_000_000_000_000;
const HOT_X: u16 = 1167;
const HOT_Y: u16 = 601;
const HOT_MASK_CODE: u64 = 770_448;

fn expect_err<T, E>(
    result: std::result::Result<T, E>,
    context: &str,
) -> anyhow::Result<E> {
    match result {
        Ok(_) => Err(anyhow!("{context}: expected error")),
        Err(error) => Ok(error),
    }
}

struct Evt3Encoder {
    words: Vec<u16>,
    current_t: u64,
    overflows: u32,
    previous_msb_t: u16,
    previous_lsb_t: u16,
}

impl Evt3Encoder {
    fn new() -> Self {
        Self {
            words: Vec::new(),
            current_t: 0,
            overflows: 0,
            previous_msb_t: 0,
            previous_lsb_t: 0,
        }
    }

    fn encode(mut self, events: &[NativeEvent]) -> Vec<u8> {
        let mut ordered = events.to_vec();
        ordered.sort_by_key(|event| (event.t_us, event.y, event.x, event.on));
        for event in ordered {
            self.set_time(event.t_us);
            self.words.push(event.y & 0x07ff);
            self.words
                .push(0x2000 | (u16::from(event.on) << 11) | (event.x & 0x07ff));
        }
        self.words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect()
    }

    fn set_time(&mut self, target: u64) {
        assert!(target >= self.current_t);
        while u64::from(self.overflows) < (target >> 24) {
            self.advance_msb(0x0fff);
            self.words.push(0x8000);
            self.overflows += 1;
            self.previous_msb_t = 0;
            self.previous_lsb_t = 0;
        }
        let target_msb = ((target >> 12) & 0x0fff) as u16;
        let target_lsb = (target & 0x0fff) as u16;
        self.advance_msb(target_msb);
        if target_lsb != self.previous_lsb_t {
            self.words.push(0x6000 | target_lsb);
            self.previous_lsb_t = target_lsb;
        }
        self.current_t = target;
    }

    fn advance_msb(&mut self, target: u16) {
        while self.previous_msb_t != target {
            let delta = i32::from(target) - i32::from(self.previous_msb_t);
            let next = if delta > 2047 {
                self.previous_msb_t.wrapping_add(1024)
            } else {
                target
            };
            self.words.push(0x8000 | next);
            self.previous_msb_t = next;
            self.previous_lsb_t = 0;
        }
    }
}

fn write_container(
    path: &Path,
    width: u32,
    height: u32,
    phases: &[CalibrationPhase],
    events: &[NativeEvent],
) -> anyhow::Result<()> {
    let spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            "calibration-fixture",
            "calibration-test",
        )
        .context("calibration source identity")?,
        SensorGeometry::new(width, height).context("calibration sensor geometry")?,
        CREATED_NS,
        [0x5a; 16],
    )
    .with_manifest_entries(phase_markers(phases));
    let writer = RawEvt3Writer::create(
        path,
        spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("calibration library pool")?,
    )
    .context("create raw EVT3 calibration container")?;
    let payload = Evt3Encoder::new().encode(events);
    writer
        .admit_block(
            HostReceipt {
                unix_ns: CREATED_NS + 1_000_000,
                monotonic_ns: 1_000_000,
            },
            &payload,
        )
        .context("admit calibration event block")?;
    let receipt = writer.finish();
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    Ok(())
}

fn phase_markers(phases: &[CalibrationPhase]) -> Vec<ManifestEntry> {
    let mut entries = vec![ManifestEntry::new(
        CALIBRATION_PHASE_COUNT_KEY,
        phases.len().to_string(),
    )];
    for phase in phases {
        let prefix = format!("{CALIBRATION_PHASE_KEY_PREFIX}{}.", phase.index);
        entries.push(ManifestEntry::new(
            format!("{prefix}kind"),
            phase.kind.as_str(),
        ));
        entries.push(ManifestEntry::new(
            format!("{prefix}start_sensor_us"),
            phase.start_sensor_us.to_string(),
        ));
        entries.push(ManifestEntry::new(
            format!("{prefix}end_sensor_us"),
            phase.end_sensor_us.to_string(),
        ));
        entries.push(ManifestEntry::new(
            format!("{prefix}settle_us"),
            phase.settle_us.to_string(),
        ));
        entries.push(ManifestEntry::new(
            format!("{prefix}illumination_lux"),
            phase.illumination_lux.to_string(),
        ));
        entries.push(ManifestEntry::new(
            format!("{prefix}led_current_ma"),
            phase.led_current_ma.to_string(),
        ));
    }
    entries
}

fn illuminated(kind: CalibrationPhaseKind) -> bool {
    matches!(
        kind,
        CalibrationPhaseKind::WhiteLow
            | CalibrationPhaseKind::WhiteHigh
            | CalibrationPhaseKind::Red
            | CalibrationPhaseKind::Green
            | CalibrationPhaseKind::Blue
            | CalibrationPhaseKind::DeadCheck
    )
}

fn calibration_phase(
    index: usize,
    kind: CalibrationPhaseKind,
    start_sensor_us: u64,
    end_sensor_us: u64,
    settle_us: u64,
) -> CalibrationPhase {
    CalibrationPhase {
        index,
        kind,
        start_sensor_us,
        end_sensor_us,
        settle_us,
        illumination_lux: if illuminated(kind) { 120 } else { 0 },
        led_current_ma: if illuminated(kind) { 20 } else { 0 },
    }
}

fn evk4_phases() -> Vec<CalibrationPhase> {
    [
        CalibrationPhaseKind::Dark,
        CalibrationPhaseKind::WhiteLow,
        CalibrationPhaseKind::WhiteHigh,
        CalibrationPhaseKind::Red,
        CalibrationPhaseKind::Green,
        CalibrationPhaseKind::Blue,
        CalibrationPhaseKind::StuckHpfMax,
        CalibrationPhaseKind::DeadCheck,
        CalibrationPhaseKind::Dark,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, kind)| {
        let start = 1_000_000 + index as u64 * 250_000;
        calibration_phase(index, kind, start, start + 210_000, 10_000)
    })
    .collect()
}

fn evk4_geometry() -> anyhow::Result<(u16, u16)> {
    Ok((
        u16::try_from(EVK4_HOT_PIXEL_PROFILE.mask.sensor_width).context("EVK4 width")?,
        u16::try_from(EVK4_HOT_PIXEL_PROFILE.mask.sensor_height).context("EVK4 height")?,
    ))
}

fn noise_pixels(width: u16, height: u16) -> Vec<(u16, u16)> {
    let mut state = 0x2545_f491_u32;
    let mut pixels = Vec::new();
    while pixels.len() < 80 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let x = (state % u32::from(width)) as u16;
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let y = (state % u32::from(height)) as u16;
        if (i32::from(x) - i32::from(HOT_X)).abs() <= 2
            && (i32::from(y) - i32::from(HOT_Y)).abs() <= 2
        {
            continue;
        }
        if matches!((x, y), (100, 100) | (200, 200) | (3, 3)) || pixels.contains(&(x, y)) {
            continue;
        }
        pixels.push((x, y));
    }
    pixels
}

fn evk4_events(phases: &[CalibrationPhase]) -> anyhow::Result<Vec<NativeEvent>> {
    let mut events = Vec::new();
    let (width, height) = evk4_geometry()?;
    for phase in phases {
        if phase.kind == CalibrationPhaseKind::StuckHpfMax {
            continue;
        }
        for index in 0..500_u64 {
            events.push(NativeEvent {
                t_us: phase.count_start_sensor_us() + index * 400,
                x: HOT_X,
                y: HOT_Y,
                on: index.is_multiple_of(2),
            });
        }
    }
    let stuck_phase = phases
        .iter()
        .find(|phase| phase.kind == CalibrationPhaseKind::StuckHpfMax)
        .context("stuck HPF max phase")?;
    for index in 0..600_u64 {
        events.push(NativeEvent {
            t_us: stuck_phase.count_start_sensor_us() + index * 300,
            x: 100,
            y: 100,
            on: index.is_multiple_of(2),
        });
    }
    let white_low = phases
        .iter()
        .find(|phase| phase.kind == CalibrationPhaseKind::WhiteLow)
        .context("white low phase")?;
    for index in 0..1200_u64 {
        events.push(NativeEvent {
            t_us: white_low.count_start_sensor_us() + index * 150,
            x: 200,
            y: 200,
            on: index.is_multiple_of(2),
        });
    }
    let dark = phases
        .iter()
        .find(|phase| phase.kind == CalibrationPhaseKind::Dark)
        .context("dark phase")?;
    for (ordinal, (x, y)) in noise_pixels(width, height).into_iter().enumerate() {
        let count = if ordinal < 40 { 1 } else { 2 };
        for event_index in 0..count {
            events.push(NativeEvent {
                t_us: dark.count_start_sensor_us()
                    + 1_000
                    + ordinal as u64 * 500
                    + event_index * 50,
                x,
                y,
                on: ordinal.is_multiple_of(2),
            });
        }
    }
    Ok(events)
}

fn compact_profile() -> HotPixelProfile {
    HotPixelProfile {
        mask: PixelMaskProfile {
            sensor_width: 32,
            sensor_height: 24,
            maximum_entries: 4,
            code_bits: 10,
            word_count: 2,
            word_bits: 64,
            encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
        },
        detection: HotPixelDetectionProfile {
            median_multiplier: 5,
            minimum_events: 4,
            candidate_limit: 3,
            baseline_window: Duration::from_millis(5),
        },
    }
}

#[test]
fn phase_fixture_classifies_exact_hot_pixel_and_packs_its_mask_code() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let container = directory.path().join("calibration.evt3");
    let phases = evk4_phases();
    let events = evk4_events(&phases)?;
    let (width, height) = evk4_geometry()?;
    write_container(
        &container,
        u32::from(width),
        u32::from(height),
        &phases,
        &events,
    )?;

    let report = analyze_calibration_container(&container, EVK4_HOT_PIXEL_PROFILE)?;

    assert_eq!(report.profile, EVK4_HOT_PIXEL_PROFILE);
    assert_eq!(report.container, container);
    assert_eq!(report.sensor_width, u32::from(width));
    assert_eq!(report.sensor_height, u32::from(height));
    assert_eq!(report.block_count, 1);
    assert_eq!(report.event_count, 5_920);
    assert_eq!(report.trigger_count, 0);
    assert_eq!(report.events_outside_phases, 0);
    assert_eq!(report.events_in_settle, 0);
    assert_eq!(report.phases.len(), 9);
    let first_phase = report
        .phases
        .first()
        .context("first calibration phase")?;
    assert_eq!(first_phase.kind, CalibrationPhaseKind::Dark);
    assert_eq!(first_phase.events, 620);
    assert_eq!(first_phase.observed_pixels, 81);
    let stuck_phase = report
        .phases
        .get(6)
        .context("stuck HPF max calibration phase")?;
    assert_eq!(stuck_phase.kind, CalibrationPhaseKind::StuckHpfMax);
    assert_eq!(stuck_phase.events, 600);
    let last_phase = report
        .phases
        .get(8)
        .context("final calibration phase")?;
    assert_eq!(last_phase.kind, CalibrationPhaseKind::Dark);
    assert_eq!(last_phase.events, 500);
    assert_eq!(report.thresholds.dark_active_pixels, 81);
    assert_eq!(report.thresholds.dark_active_median_events, 2);
    assert_eq!(report.thresholds.dark_threshold_events, 200);
    assert_eq!(report.classification.hot_pixels, 1);
    assert_eq!(report.classification.stuck_at_pixels, 1);
    assert_eq!(report.classification.light_responsive_pixels, 1);
    assert_eq!(report.classification.quiet_pixels, 80);
    assert_eq!(
        report.classification.dead_pixels,
        u64::from(width) * u64::from(height) - 83
    );
    assert_eq!(
        report.classification.hot_pixels
            + report.classification.stuck_at_pixels
            + report.classification.light_responsive_pixels
            + report.classification.dead_pixels
            + report.classification.quiet_pixels,
        u64::from(width) * u64::from(height)
    );
    assert_eq!(report.candidates.len(), 1);

    let candidate = report
        .candidates
        .first()
        .context("hot pixel candidate")?;
    assert_eq!(candidate.rank, 0);
    assert_eq!((candidate.x, candidate.y), (HOT_X, HOT_Y));
    assert_eq!(candidate.mask_code, HOT_MASK_CODE);
    assert_eq!(candidate.dark_events, 1_000);
    assert_eq!(candidate.dark_on_events, 500);
    assert_eq!(candidate.dark_off_events, 500);
    assert_eq!(candidate.dark_excess_events, 800);
    assert_eq!(candidate.illuminated_events, 3_000);
    assert_eq!(candidate.stuck_events, 0);
    assert_eq!(candidate.dead_check_events, 500);
    assert!(candidate.confidence > 0.9);
    assert!(candidate.phase_invariance > 0.99);
    assert!(candidate.phase_modulation.abs() < 1e-9);
    assert_eq!(candidate.neighbour_dark_rate_hz, 0.0);
    assert!(candidate.isolation_ratio > 2.0);
    assert_eq!(candidate.phases.len(), 9);
    let candidate_first_phase = candidate
        .phases
        .first()
        .context("candidate first calibration phase")?;
    assert_eq!(candidate_first_phase.events, 500);
    assert_eq!(candidate_first_phase.interval_count, 499);
    assert_eq!(candidate_first_phase.mean_interval_us, Some(400.0));
    assert_eq!(candidate_first_phase.minimum_interval_us, Some(400));
    assert_eq!(candidate_first_phase.maximum_interval_us, Some(400));
    let candidate_stuck_phase = candidate
        .phases
        .get(6)
        .context("candidate stuck phase")?;
    assert_eq!(candidate_stuck_phase.events, 0);
    let candidate_dead_check = candidate
        .phases
        .get(7)
        .context("candidate dead check phase")?;
    assert_eq!(candidate_dead_check.kind, CalibrationPhaseKind::DeadCheck);
    assert_eq!(candidate_dead_check.events, 500);

    assert_eq!(report.mask.entries.len(), 1);
    let mask_entry = report
        .mask
        .entries
        .first()
        .context("packed hot pixel mask entry")?;
    assert_eq!(mask_entry.slot, 0);
    assert_eq!(mask_entry.code, HOT_MASK_CODE);
    assert_eq!(
        mask_entry.code,
        EVK4_HOT_PIXEL_PROFILE
            .mask
            .pixel_code(HOT_X, HOT_Y)
            .context("EVK4 hot pixel mask code")?
    );
    assert_eq!(
        report.mask.words.len(),
        EVK4_HOT_PIXEL_PROFILE.mask.word_count
    );
    assert_eq!(
        EVK4_HOT_PIXEL_PROFILE
            .mask
            .read_entry(&report.mask.words, 0),
        Some(HOT_MASK_CODE)
    );
    Ok(())
}

#[test]
fn compact_profile_geometry_drives_counts_and_mask_codes() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let container = directory.path().join("compact.evt3");
    let profile = compact_profile();
    let width = profile.mask.sensor_width;
    let height = profile.mask.sensor_height;
    let phases = vec![
        calibration_phase(0, CalibrationPhaseKind::Dark, 0, 10_000, 1_000),
        calibration_phase(1, CalibrationPhaseKind::WhiteLow, 10_000, 20_000, 1_000),
    ];
    let dark_phase = phases.first().context("dark phase")?;
    let mut events = Vec::new();
    let hot_pixels = [(7, 5, 30_u64, 250_u64), (9, 6, 12_u64, 600_u64)];
    for phase in &phases {
        for (x, y, count, spacing) in hot_pixels {
            for index in 0..count {
                events.push(NativeEvent {
                    t_us: phase.count_start_sensor_us() + index * spacing,
                    x,
                    y,
                    on: index.is_multiple_of(2),
                });
            }
        }
    }
    for index in 0..20_u64 {
        events.push(NativeEvent {
            t_us: dark_phase.count_start_sensor_us() + 300 + index * 100,
            x: 10 + (index % 16) as u16,
            y: 10 + (index / 16) as u16,
            on: index.is_multiple_of(2),
        });
    }
    events.push(NativeEvent {
        t_us: dark_phase.count_start_sensor_us() + 500,
        x: 1,
        y: 1,
        on: true,
    });
    events.push(NativeEvent {
        t_us: dark_phase.count_start_sensor_us() + 1_500,
        x: 2,
        y: 2,
        on: false,
    });
    write_container(&container, width, height, &phases, &events)?;

    let report = analyze_calibration_container(&container, profile)?;

    assert_eq!(report.sensor_width, width);
    assert_eq!(report.sensor_height, height);
    assert_eq!(report.event_count, 106);
    assert_eq!(report.classification.hot_pixels, 2);
    assert_eq!(report.classification.quiet_pixels, 22);
    assert_eq!(
        report.classification.dead_pixels,
        u64::from(width) * u64::from(height) - 24
    );
    assert_eq!(report.candidates.len(), 2);
    let strongest_code = profile
        .mask
        .pixel_code(7, 5)
        .context("strongest hot pixel mask code")?;
    let second_code = profile
        .mask
        .pixel_code(9, 6)
        .context("second hot pixel mask code")?;
    let strongest = report
        .candidates
        .first()
        .context("strongest hot pixel candidate")?;
    assert_eq!((strongest.x, strongest.y), (7, 5));
    assert_eq!(strongest.mask_code, strongest_code);
    assert_eq!(strongest.dark_excess_events, 25);
    assert!(strongest.confidence > 0.9);
    let second = report
        .candidates
        .get(1)
        .context("second hot pixel candidate")?;
    assert_eq!((second.x, second.y), (9, 6));
    assert_eq!(second.mask_code, second_code);
    assert_eq!(second.dark_excess_events, 7);
    assert!(second.confidence > 0.9);
    assert_eq!(report.mask.entries.len(), 2);
    let first_mask_entry = report
        .mask
        .entries
        .first()
        .context("first packed mask entry")?;
    assert_eq!(first_mask_entry.slot, 0);
    assert_eq!(first_mask_entry.code, strongest_code);
    let second_mask_entry = report
        .mask
        .entries
        .get(1)
        .context("second packed mask entry")?;
    assert_eq!(second_mask_entry.slot, 1);
    assert_eq!(second_mask_entry.code, second_code);
    assert_eq!(report.mask.words.len(), profile.mask.word_count);
    assert_eq!(
        profile.mask.read_entry(&report.mask.words, 0),
        Some(strongest_code)
    );
    assert_eq!(
        profile.mask.read_entry(&report.mask.words, 1),
        Some(second_code)
    );
    assert_eq!(report.thresholds.dark_active_pixels, 24);
    assert_eq!(report.thresholds.dark_active_median_events, 1);
    assert_eq!(report.thresholds.dark_threshold_events, 5);
    Ok(())
}

#[test]
fn analysis_refuses_malformed_phase_markers_with_typed_errors() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let container = directory.path().join("overlapping.evt3");
    let phases = vec![
        calibration_phase(0, CalibrationPhaseKind::Dark, 0, 100_000, 1_000),
        calibration_phase(1, CalibrationPhaseKind::WhiteLow, 50_000, 150_000, 1_000),
    ];
    let events = vec![NativeEvent {
        t_us: 10_000,
        x: HOT_X,
        y: HOT_Y,
        on: true,
    }];
    let (width, height) = evk4_geometry()?;
    write_container(
        &container,
        u32::from(width),
        u32::from(height),
        &phases,
        &events,
    )?;

    let error = expect_err(
        analyze_calibration_container(&container, EVK4_HOT_PIXEL_PROFILE),
        "overlapping phase markers must be rejected",
    )?;
    assert!(matches!(
        error,
        CalibrationAnalysisError::Markers(CalibrationMarkerError::OverlappingPhases { .. })
    ));
    Ok(())
}

#[test]
fn analysis_refuses_profile_geometry_that_does_not_match_the_container() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let container = directory.path().join("geometry.evt3");
    let phases = evk4_phases();
    let events = evk4_events(&phases)?;
    let (width, height) = evk4_geometry()?;
    write_container(
        &container,
        u32::from(width),
        u32::from(height),
        &phases,
        &events,
    )?;

    let profile = compact_profile();
    let error = expect_err(
        analyze_calibration_container(&container, profile),
        "mismatched profile geometry must be rejected",
    )?;
    assert!(matches!(
        error,
        CalibrationAnalysisError::GeometryMismatch {
            container_width,
            container_height,
            profile_width,
            profile_height,
        } if container_width == u32::from(width)
            && container_height == u32::from(height)
            && profile_width == profile.mask.sensor_width
            && profile_height == profile.mask.sensor_height
    ));
    Ok(())
}
