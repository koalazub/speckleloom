use super::*;
use sha2::{Digest, Sha256};

#[test]
fn importer_trigger_capacity_fails_visibly_instead_of_silent_prefix_success() {
    let scratch = Scratch::new();
    let source = scratch.0.join("trigger-capacity.mcap");
    let output = scratch.0.join("trigger-capacity.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "trigger-capacity".into(),
            width: 4,
            height: 3,
        },
        None,
    )
    .unwrap();
    let edges = (0..=MAX_DISPLAYED_TRIGGER_EDGES)
        .map(|index| NativeTrigger {
            t_us: 1_000_000 + index,
            id: 1,
            rising: true,
        })
        .collect::<Vec<_>>();
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![],
            triggers: edges,
            sensor_clock_us: 1_000_000 + MAX_DISPLAYED_TRIGGER_EDGES + 1,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new("trigger-capacity-test")
        .save(&output)
        .unwrap();
    let error = stream_source(
        &source,
        rec,
        DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: u128::from(1_000_000 + MAX_DISPLAYED_TRIGGER_EDGES + 1),
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .expect_err("trigger capacity overflow must fail");
    assert!(error.contains("trigger capacity"), "{error}");
    assert!(error.contains("increase") || error.contains("Narrow"));
    let chunks = decode(&output);
    let displayed = chunks
        .iter()
        .filter(|chunk| chunk.entity_path() == &EntityPath::from("triggers/raw/edges"))
        .map(|chunk| chunk.num_rows() as u64)
        .sum::<u64>();
    assert_eq!(displayed, MAX_DISPLAYED_TRIGGER_EDGES);
    assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_display_capacities_bound_sampling_and_buffers() {
    assert_eq!(MAX_DISPLAYED_EVENTS_PER_POLARITY, 100_000);
    assert_eq!(MAX_DISPLAYED_TRIGGER_EDGES, 100_000);
    assert_eq!(OVERVIEW_STRIDE, 256);
    assert!(BATCH_ROWS * std::mem::size_of::<NativeEvent>() <= 64 * 1024);
    assert!(BATCH_ROWS * std::mem::size_of::<NativeTrigger>() <= 64 * 1024);
}

#[test]
fn spatial_roi_parse_and_validation_rules() {
    let roi = SpatialRoi::parse("100, 50, 164, 114").unwrap();
    assert_eq!(roi.width_px(), 64);
    assert_eq!(roi.height_px(), 64);
    assert_eq!(roi.area_px(), 4096);
    assert_eq!(roi.format_compact(), "100,50,164,114");
    assert!(roi.contains(100, 50));
    assert!(roi.contains(163, 113));
    assert!(!roi.contains(164, 50));
    assert!(!roi.contains(100, 114));
    assert!(SpatialRoi::parse("100,50,100,114").is_err());
    assert!(SpatialRoi::parse("100,50,80,114").is_err());
    assert!(SpatialRoi::parse("100,50,164").is_err());
    assert!(
        DisplayCoverage {
            compare_roi: Some(roi),
            ..DisplayCoverage::default()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn trigger_window_resolution_filters_edges_and_rejects_out_of_range() {
    let scratch = Scratch::new();
    let source = scratch.0.join("triggers-window.mcap");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            serial: "TEST".into(),
            name: "EVK4".into(),
            width: 64,
            height: 64,
        },
        None,
    )
    .unwrap();
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 1_000_000,
                x: 10,
                y: 10,
                on: true,
            }],
            triggers: vec![
                NativeTrigger {
                    t_us: 1_100_000,
                    id: 0,
                    rising: false,
                },
                NativeTrigger {
                    t_us: 2_100_000,
                    id: 0,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 3_100_000,
                    id: 0,
                    rising: false,
                },
            ],
            sensor_clock_us: 3_200_000,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();

    let inventory = list_triggers(&source).unwrap();
    assert_eq!(inventory.triggers.len(), 3);
    assert_eq!(inventory.geometry_px, Some((64, 64)));

    let falling_second = resolve_trigger_window(
        &source,
        TriggerWindowSpec {
            index: 1,
            edge: TriggerEdgeFilter::Falling,
            pre_us: 50_000,
            post_us: 450_000,
        },
    )
    .unwrap();
    assert_eq!(falling_second.anchor_us, 3_100_000);
    assert_eq!(falling_second.start_us, 3_050_000);
    assert_eq!(falling_second.end_us_exclusive, 3_550_000);
    assert_eq!(falling_second.matching_triggers_total, 2);

    let rising_first = resolve_trigger_window(
        &source,
        TriggerWindowSpec {
            index: 0,
            edge: TriggerEdgeFilter::Rising,
            pre_us: 25_000,
            post_us: 175_000,
        },
    )
    .unwrap();
    assert_eq!(rising_first.anchor_us, 2_100_000);
    assert_eq!(rising_first.start_us, 2_075_000);
    assert_eq!(rising_first.end_us_exclusive, 2_275_000);

    let out_of_range = resolve_trigger_window(
        &source,
        TriggerWindowSpec {
            index: 1,
            edge: TriggerEdgeFilter::Rising,
            pre_us: 10_000,
            post_us: 10_000,
        },
    )
    .unwrap_err();
    assert!(out_of_range.contains("out of range"), "{out_of_range}");
}

#[test]
fn roi_single_impulse_logs_lossless_cube_slice_minimap_kymographs_raster_rates_and_compare() {
    let scratch = Scratch::new();
    let source = scratch.0.join("roi-impulse.mcap");
    let output = scratch.0.join("roi-impulse.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            serial: "TEST".into(),
            name: "EVK4".into(),
            width: 128,
            height: 96,
        },
        None,
    )
    .unwrap();
    let primary = SpatialRoi::new(32, 24, 64, 56).unwrap();
    let compare = SpatialRoi::new(80, 24, 112, 56).unwrap();
    let mut events = Vec::new();
    let mut expected_primary = 0_u64;
    for step in 0_u64..400 {
        let t_us = 2_000_000 + step * 500;
        events.push(NativeEvent {
            t_us,
            x: (step % 24) as u16,
            y: (step % 20) as u16,
            on: step % 2 == 0,
        });
        if step % 2 == 0 {
            events.push(NativeEvent {
                t_us: t_us + 100,
                x: 32 + ((step / 2) % 32) as u16,
                y: 24 + ((step / 4) % 32) as u16,
                on: step % 4 == 0,
            });
            expected_primary += 1;
        }
        if step % 5 == 0 {
            events.push(NativeEvent {
                t_us: t_us + 200,
                x: 80 + ((step / 5) % 32) as u16,
                y: 24 + ((step / 10) % 32) as u16,
                on: step % 10 == 0,
            });
        }
    }
    recorder
        .submit(Arc::new(NativeBatch {
            events,
            triggers: vec![NativeTrigger {
                t_us: 2_050_000,
                id: 0,
                rising: false,
            }],
            sensor_clock_us: 2_200_000,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();

    let before = Sha256::digest(fs::read(&source).unwrap());
    let coverage = DisplayCoverage {
        start_us: 2_000_000,
        end_us_exclusive: 2_200_000,
        stride: 1,
        roi: Some(primary),
        compare_roi: Some(compare),
        anchor_us: Some(2_050_000),
    };
    let summary = run_to_rrd(&source, &output, coverage).unwrap();
    assert_eq!(summary.events_displayed, expected_primary);
    assert_eq!(summary.triggers_displayed, 1);

    let chunks = decode(&output);
    for entity in [
        "/roi/context/activity",
        "/roi/context/boxes",
        "/roi/status",
        "/roi/primary/cube/events/on",
        "/roi/primary/cube/events/off",
        "/roi/primary/cube/axes_box",
        "/roi/primary/cube/trigger_planes",
        "/roi/primary/cube/cursor_plane",
        "/roi/primary/cube/cursor_plane/frame",
        "/roi/primary/plane/on",
        "/roi/primary/plane/off",
        "/roi/primary/plane/roi_frame",
        "/roi/primary/kymograph/x_time/image",
        "/roi/primary/kymograph/x_time/cursor",
        "/roi/primary/kymograph/x_time/triggers",
        "/roi/primary/kymograph/y_time/image",
        "/roi/primary/kymograph/y_time/cursor",
        "/roi/primary/kymograph/y_time/triggers",
        "/roi/primary/raster/on",
        "/roi/primary/raster/off",
        "/roi/primary/raster/guides",
        "/roi/primary/raster/triggers",
        "/roi/primary/raster/cursor",
        "/roi/primary/raster/status",
        "/roi/primary/rates/total",
        "/roi/primary/polarity_balance",
        "/roi/compare/cube/events/on",
        "/roi/compare/cube/events/off",
        "/roi/compare/kymograph/x_time/image",
        "/roi/compare/rates/total",
    ] {
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.entity_path().to_string() == entity),
            "missing ROI entity {entity}"
        );
    }

    let roi_status = text(&chunks, "roi/status");
    assert!(roi_status.contains("primary=32,24,64,56"), "{roi_status}");
    assert!(roi_status.contains("compare=80,24,112,56"), "{roi_status}");
    assert!(roi_status.contains("stride=1"), "{roi_status}");
    assert!(
        roi_status.contains("not calibrated contact onset"),
        "{roi_status}"
    );

    let decoder = rerun::external::re_log_encoding::Decoder::decode_eager(BufReader::new(
        fs::File::open(&output).unwrap(),
    ))
    .unwrap();
    let messages = decoder.collect::<Result<Vec<_>, _>>().unwrap();
    let first_sensor_chunk = messages
        .iter()
        .position(|message| {
            let LogMsg::ArrowMsg(_, arrow) = message else {
                return false;
            };
            rerun::log::Chunk::from_arrow_msg(arrow)
                .map(|chunk| chunk.timelines().contains_key(&SENSOR_TIMELINE.into()))
                .unwrap_or(false)
        })
        .expect("expected sensor_time chunk");
    let blueprint_activation = messages
        .iter()
        .position(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
        .expect("expected blueprint activation");
    assert!(first_sensor_chunk < blueprint_activation);

    let blueprint_text = messages
        .iter()
        .filter_map(|message| match message {
            LogMsg::ArrowMsg(_, arrow) => Some(format!("{arrow:?}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(blueprint_text.contains("Speckle Flow (1 ms)"));
    assert!(blueprint_text.contains("Why Not Frames?"));
    assert!(blueprint_text.contains("Motion & Vibrations"));
    assert!(blueprint_text.contains("ROI vs Compare"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn speckle_kinematics_logs_1ms_flow_derivatives_frame_comparison_and_vibration_suite() {
    let scratch = Scratch::new();
    let source = scratch.0.join("speckle-kinematics.mcap");
    let output = scratch.0.join("speckle-kinematics.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            serial: "TEST".into(),
            name: "EVK4".into(),
            width: 128,
            height: 96,
        },
        None,
    )
    .unwrap();
    let mut events = Vec::new();
    for ms in 0_u64..320 {
        let phase = 2.0 * std::f64::consts::PI * 20.0 * (ms as f64 / 1000.0);
        let dir = if phase.cos() >= 0.0 { 1_i32 } else { -1_i32 };
        let base_x = 44 + ((phase.sin() * 8.0).round() as i32);
        for step in 0_i32..4 {
            let t_us = 1_000_000 + ms * 1_000 + (step as u64) * 200;
            for dy in 0_i32..24 {
                let x = (base_x + step * dir).clamp(2, 125) as u16;
                let y = (36 + dy) as u16;
                events.push(NativeEvent {
                    t_us,
                    x,
                    y,
                    on: (dy + step) % 2 == 0,
                });
            }
        }
    }
    recorder
        .submit(Arc::new(NativeBatch {
            events,
            triggers: vec![NativeTrigger {
                t_us: 1_120_000,
                id: 0,
                rising: false,
            }],
            sensor_clock_us: 1_320_000,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();

    let summary = run_to_rrd(&source, &output, DisplayCoverage::default()).unwrap();
    assert!(summary.events_seen > 10_000);
    let chunks = decode(&output);
    for entity in [
        "/kinematics/flow_field/surface",
        "/kinematics/flow_field/vectors",
        "/kinematics/flow_field/roi_box",
        "/kinematics/spatial/distribution",
        "/kinematics/spatial/roi_box",
        "/kinematics/rates/total_khz",
        "/kinematics/rates/same_pol_khz",
        "/kinematics/velocity/speed_px_per_ms",
        "/kinematics/velocity/signed_axis_px_per_ms",
        "/kinematics/derivatives/rate_deriv_khz_per_ms",
        "/kinematics/kinematic_deriv/flow_accel_px_per_ms2",
        "/kinematics/kinematic_deriv/boiling_rate_per_ms",
        "/kinematics/frames_vs_events/fps30",
        "/kinematics/frames_vs_events/fps100",
        "/kinematics/frames_vs_events/event_native/surface",
        "/kinematics/frames_vs_events/collapse/axes",
        "/kinematics/frames_vs_events/collapse/points",
        "/kinematics/frames_vs_events/summary",
        "/kinematics/spectrum/unsigned/image",
        "/kinematics/spectrum/unsigned/cursor",
        "/kinematics/spectrum/unsigned/triggers",
        "/kinematics/spectrum/signed/image",
        "/kinematics/spectrum/signed/cursor",
        "/kinematics/spectrum/signed/triggers",
        "/kinematics/motion/frequency/signed_f0_hz",
        "/kinematics/motion/frequency/unsigned_f_hz",
        "/kinematics/motion/amplitude/displacement_px",
        "/kinematics/motion/amplitude/displacement_env_px",
        "/kinematics/motion/modes/coherence_r",
        "/kinematics/motion/modes/boiling_index",
        "/kinematics/motion/modes/vibration_ratio",
        "/kinematics/motion/field_ops/divergence_per_ms",
        "/kinematics/motion/field_ops/curl_per_ms",
        "/kinematics/motion/summary",
    ] {
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.entity_path().to_string() == entity),
            "missing kinematics entity {entity}"
        );
    }
    let motion_summary = text(&chunks, "kinematics/motion/summary");
    assert!(motion_summary.contains("bin=1000 us"), "{motion_summary}");
    assert!(motion_summary.contains("triggers=1"), "{motion_summary}");
    assert!(
        motion_summary.contains("Evidence boundary: optical speckle kinematics only"),
        "{motion_summary}"
    );
    let frames_summary = text(&chunks, "kinematics/frames_vs_events/summary");
    assert!(frames_summary.contains("1ms="), "{frames_summary}");
    assert!(frames_summary.contains("33ms="), "{frames_summary}");
}

#[test]
fn roi_out_of_bounds_fails_visibly_and_empty_roi_interval_omits_sensor_timeline() {
    let scratch = Scratch::new();
    let source = scratch.0.join("roi-bounds.mcap");
    fixture(&source, 8, false);

    let out_of_bounds = run_to_rrd(
        &source,
        &scratch.0.join("oob.rrd"),
        DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: 1_000_100,
            stride: 1,
            roi: Some(SpatialRoi::new(0, 0, 5, 3).unwrap()),
            compare_roi: None,
            anchor_us: None,
        },
    )
    .unwrap_err();
    assert!(
        out_of_bounds.contains("exceeds recorded sensor geometry"),
        "{out_of_bounds}"
    );

    let empty_output = scratch.0.join("empty-roi.rrd");
    let summary = run_to_rrd(
        &source,
        &empty_output,
        DisplayCoverage {
            start_us: 1,
            end_us_exclusive: 2,
            stride: 1,
            roi: Some(SpatialRoi::new(0, 0, 2, 2).unwrap()),
            compare_roi: None,
            anchor_us: None,
        },
    )
    .unwrap();
    assert_eq!(summary.events_displayed, 0);
    let chunks = decode(&empty_output);
    assert!(text(&chunks, "roi/status").contains("no events or triggers"));
    assert!(
        !chunks
            .iter()
            .any(|chunk| chunk.timelines().contains_key(&SENSOR_TIMELINE.into()))
    );
}

#[test]
fn default_open_in_rerun_populates_roi_across_entire_recording_timeline() {
    let scratch = Scratch::new();
    let source = scratch.0.join("auto-roi-full-timeline.mcap");
    let output = scratch.0.join("auto-roi-full-timeline.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            serial: "TEST".into(),
            name: "EVK4".into(),
            width: 128,
            height: 96,
        },
        None,
    )
    .unwrap();
    let mut events = Vec::new();
    for step in 0_u64..400 {
        let t_us = 1_000_000 + step * 7_500;
        events.push(NativeEvent {
            t_us,
            x: 48 + (step % 32) as u16,
            y: 32 + ((step / 2) % 32) as u16,
            on: step % 2 == 0,
        });
        events.push(NativeEvent {
            t_us: t_us + 500,
            x: 12 + (step % 32) as u16,
            y: 9 + ((step / 2) % 32) as u16,
            on: step % 3 == 0,
        });
    }
    recorder
        .submit(Arc::new(NativeBatch {
            events,
            triggers: vec![
                NativeTrigger {
                    t_us: 1_200_000,
                    id: 0,
                    rising: false,
                },
                NativeTrigger {
                    t_us: 3_500_000,
                    id: 0,
                    rising: true,
                },
            ],
            sensor_clock_us: 4_000_000,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();

    let summary = run_to_rrd(&source, &output, DisplayCoverage::default()).unwrap();
    assert!(summary.events_displayed > 0);
    let chunks = decode(&output);
    for entity in [
        "/roi/context/activity",
        "/roi/context/boxes",
        "/roi/status",
        "/roi/primary/cube/events",
        "/roi/primary/cube/events/on",
        "/roi/primary/cube/events/off",
        "/roi/primary/cube/events/time_rings",
        "/roi/primary/cube/events/trigger_planes",
        "/roi/primary/cube/cursor_plane/frame",
        "/roi/primary/kymograph/x_time/image",
        "/roi/primary/raster/on",
        "/roi/primary/rates/total",
        "/roi/compare/cube/events/on",
        "/roi/compare/kymograph/x_time/image",
        "/roi/compare/rates/total",
    ] {
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.entity_path().to_string() == entity),
            "missing full-timeline auto-ROI entity {entity}"
        );
    }
    let status = text(&chunks, "roi/status");
    assert!(status.contains("seen=400, displayed=400"), "{status}");
    assert!(status.contains("triggers_in_interval=2"), "{status}");
    assert!(status.contains("stride=1"), "{status}");
}
