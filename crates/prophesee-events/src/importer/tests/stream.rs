use super::*;
use crate::importer::coverage::{
    capacity_safe_stride, expects_sensor_timeline, image_interval_us, source_statistics,
};
use sha2::{Digest, Sha256};

#[test]
fn importer_late_selected_interval_is_exact_and_never_blends_with_earlier_events() {
    let scratch = Scratch::new();
    let source = scratch.0.join("late-selection.mcap");
    let output = scratch.0.join("late-selection.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "late-selection".into(),
            width: 1280,
            height: 720,
        },
        None,
    )
    .unwrap();
    let mut events = (0..30_000_u64)
        .map(|index| NativeEvent {
            t_us: index,
            x: 1,
            y: 2,
            on: true,
        })
        .collect::<Vec<_>>();
    events.extend([
        NativeEvent {
            t_us: 10_000_000,
            x: 11,
            y: 22,
            on: true,
        },
        NativeEvent {
            t_us: 10_000_005,
            x: 33,
            y: 44,
            on: false,
        },
        NativeEvent {
            t_us: 10_000_010,
            x: 55,
            y: 66,
            on: true,
        },
    ]);
    recorder
        .submit(Arc::new(NativeBatch {
            events,
            triggers: vec![
                NativeTrigger {
                    t_us: 10,
                    id: 1,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 10_000_001,
                    id: 7,
                    rising: true,
                },
            ],
            sensor_clock_us: 10_000_011,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new("late-selection-test")
        .save(&output)
        .unwrap();
    let summary = stream_source(
        &source,
        rec,
        DisplayCoverage {
            start_us: 10_000_000,
            end_us_exclusive: 10_000_010,
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .unwrap();
    assert_eq!(summary.events_seen, 30_003);
    assert_eq!(summary.events_displayed, 2);
    assert_eq!(summary.triggers_seen, 2);
    assert_eq!(summary.triggers_displayed, 1);
    let chunks = decode(&output);
    assert_eq!(
        points(&chunks, "events/raw/plane/on"),
        vec![(10_000_000, [11.0, 22.0])]
    );
    assert_eq!(
        points(&chunks, "events/raw/plane/off"),
        vec![(10_000_005, [33.0, 44.0])]
    );
    let edges = text(&chunks, "triggers/raw/edges");
    assert!(edges.contains("sensor_time_us=10000001 id=7 rising=true"));
    assert!(!edges.contains("sensor_time_us=10 id=1"));
    assert!(text(&chunks, "recording/source").contains("Display interval [10000000, 10000010)"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_owner_exit_stops_decoding_and_preserves_source() {
    let scratch = Scratch::new();
    let source = scratch.0.join("owner-exit.mcap");
    let output = scratch.0.join("partial.rrd");
    fixture(&source, BATCH_ROWS as u64 * 4, false);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new("owner-exit-test")
        .save(&output)
        .unwrap();
    let mut checks = 0;
    let result = stream_source_while(
        &source,
        rec,
        DisplayCoverage {
            stride: 1,
            ..DisplayCoverage::default()
        },
        || {
            checks += 1;
            checks == 1
        },
    );
    assert!(result.unwrap_err().contains("owning Rerun Viewer closed"));
    assert_eq!(checks, 2);
    let chunks = decode(&output);
    assert!(
        points(&chunks, "events/raw/plane/on").len()
            + points(&chunks, "events/raw/plane/off").len()
            <= BATCH_ROWS
    );
    assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_dense_empty_trigger_channel_has_late_coverage_without_watermark_queue() {
    let scratch = Scratch::new();
    let source = scratch.0.join("dense.mcap");
    let output = scratch.0.join("dense.rrd");
    let count = 600_001;
    fixture(&source, count, false);
    let rec = RecordingStreamBuilder::new("dense-importer-test")
        .save(&output)
        .unwrap();
    let summary = stream_source(&source, rec, DisplayCoverage::default()).unwrap();
    let chunks = decode(&output);
    let rows = points(&chunks, "events/raw/plane/on");
    let on_count = count.div_ceil(2);
    assert_eq!(summary.events_seen, count);
    assert_eq!(
        summary.events_displayed,
        2 * ((on_count - 1) / OVERVIEW_STRIDE + 1)
    );
    assert_eq!(summary.triggers_seen, 0);
    assert_eq!(summary.triggers_displayed, 0);
    assert_eq!(rows.len() as u64, (on_count - 1) / OVERVIEW_STRIDE + 1);
    assert_eq!(
        rows.last().unwrap().0 as u64,
        1_000_000 + (on_count - 1) / OVERVIEW_STRIDE * OVERVIEW_STRIDE * 2
    );
    assert!(!points(&chunks, "events/raw/plane/off").is_empty());
    assert!(rows.last().unwrap().0 > 1_400_000);
    assert!(text(&chunks, "recording/integrity").contains("0 recorded trigger edges"));
}

#[test]
fn importer_sparse_dual_stream_does_not_join_or_stall_and_empty_source_finishes() {
    let scratch = Scratch::new();
    for count in [0, 400_003] {
        let source = scratch.0.join(format!("{count}.mcap"));
        let output = scratch.0.join(format!("{count}.rrd"));
        fixture(&source, count, true);
        let rec = RecordingStreamBuilder::new("sparse-importer-test")
            .save(&output)
            .unwrap();
        stream_source(&source, rec, DisplayCoverage::default()).unwrap();
        let chunks = decode(&output);
        assert!(text(&chunks, "recording/integrity").contains(&format!("{count} original events")));
        if count > 0 {
            assert!(text(&chunks, "triggers/raw/edges").contains("rising=false"));
        }
    }
}

#[test]
fn importer_emits_useful_points_before_footer_validation_and_marks_incomplete() {
    let scratch = Scratch::new();
    let source = scratch.0.join("truncated.mcap");
    let output = scratch.0.join("partial.rrd");
    fixture(&source, 4, false);
    let mut bytes = fs::read(&source).unwrap();
    bytes.truncate(bytes.len() - 8);
    fs::write(&source, &bytes).unwrap();
    let rec = RecordingStreamBuilder::new("incomplete-importer-test")
        .save(&output)
        .unwrap();
    assert!(
        stream_source(
            &source,
            rec,
            DisplayCoverage {
                stride: 1,
                ..DisplayCoverage::default()
            }
        )
        .is_err()
    );
    let chunks = decode(&output);
    assert!(!points(&chunks, "events/raw/plane/on").is_empty());
    assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
    assert_eq!(fs::read(&source).unwrap(), bytes);
}

#[test]
fn importer_trigger_only_keeps_exact_edges_without_fabricating_events() {
    let scratch = Scratch::new();
    let source = scratch.0.join("trigger-only.mcap");
    let output = scratch.0.join("trigger-only.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "trigger-only".into(),
            width: 4,
            height: 3,
        },
        None,
    )
    .unwrap();
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![],
            triggers: vec![
                NativeTrigger {
                    t_us: 1_000_100,
                    id: 3,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 1_000_200,
                    id: 3,
                    rising: false,
                },
            ],
            sensor_clock_us: 1_000_200,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();
    let rec = RecordingStreamBuilder::new("trigger-only-importer-test")
        .save(&output)
        .unwrap();
    stream_source(&source, rec, DisplayCoverage::default()).unwrap();
    let chunks = decode(&output);
    assert!(points(&chunks, "events/raw/plane/on").is_empty());
    let edges = text(&chunks, "triggers/raw/edges");
    assert!(edges.contains("sensor_time_us=1000100 id=3 rising=true"));
    assert!(edges.contains("sensor_time_us=1000200 id=3 rising=false"));
    assert!(
        text(&chunks, "recording/integrity")
            .contains("0 original events; 0 displayed. 2 recorded trigger edges")
    );
}

#[test]
fn importer_trigger_only_edges_survive_invalid_footer_and_mark_incomplete() {
    let scratch = Scratch::new();
    let source = scratch.0.join("trigger-only-truncated.mcap");
    let output = scratch.0.join("trigger-only-truncated.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "trigger-only-truncated".into(),
            width: 4,
            height: 3,
        },
        None,
    )
    .unwrap();
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![],
            triggers: vec![
                NativeTrigger {
                    t_us: 1_000_100,
                    id: 3,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 1_000_200,
                    id: 3,
                    rising: false,
                },
            ],
            sensor_clock_us: 1_000_200,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    recorder.finish().unwrap();
    let mut bytes = fs::read(&source).unwrap();
    bytes.truncate(bytes.len() - 8);
    fs::write(&source, &bytes).unwrap();
    let rec = RecordingStreamBuilder::new("trigger-only-truncated-test")
        .save(&output)
        .unwrap();
    assert!(
        stream_source(&source, rec, DisplayCoverage::default()).is_err(),
        "truncated footer must fail EOF validation"
    );
    let chunks = decode(&output);
    let edges = text(&chunks, "triggers/raw/edges");
    assert!(edges.contains("sensor_time_us=1000100 id=3 rising=true"));
    assert!(edges.contains("sensor_time_us=1000200 id=3 rising=false"));
    assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
    assert_eq!(fs::read(&source).unwrap(), bytes);
}

#[test]
fn importer_headless_rrd_readback_preserves_selected_rows_and_source() {
    let scratch = Scratch::new();
    let source = scratch.0.join("headless.mcap");
    let output = scratch.0.join("headless.rrd");
    fixture(&source, 5, true);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let summary = run_to_rrd(
        &source,
        &output,
        DisplayCoverage {
            start_us: 1_000_001,
            end_us_exclusive: 1_000_005,
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .expect("write headless observation RRD");
    assert_eq!(summary.events_seen, 5);
    assert_eq!(summary.events_displayed, 4);
    assert_eq!(summary.triggers_seen, 1);
    assert_eq!(summary.triggers_displayed, 1);
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    let chunks = decode(&output);
    assert_eq!(
        points(&chunks, "events/raw/plane/on"),
        vec![(1_000_002, [2.0, 2.0]), (1_000_004, [0.0, 1.0])]
    );
    assert_eq!(
        points(&chunks, "events/raw/plane/off"),
        vec![(1_000_001, [1.0, 1.0]), (1_000_003, [3.0, 0.0])]
    );
    assert!(
        text(&chunks, "triggers/raw/edges").contains("sensor_time_us=1000001 id=7 rising=true")
    );
    assert!(text(&chunks, "recording/source").contains("Display interval [1000001, 1000005)"));
    assert!(text(&chunks, "recording/source").contains(&format!(
        "{MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity"
    )));
    assert!(text(&chunks, "recording/integrity").contains("Complete source scan"));
}

#[test]
fn piezo_samples_reach_offline_rrd_on_device_timeline() {
    use native_stream_types::{PiezoBatch, PiezoSample};

    let scratch = Scratch::new();
    let source = scratch.0.join("piezo-offline.mcap");
    let output = scratch.0.join("piezo-offline.rrd");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "importer-tests".into(),
            width: 4,
            height: 3,
        },
        None,
    )
    .unwrap();
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 1_000_000,
                x: 1,
                y: 1,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1_000_000,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    let mut samples = Vec::new();
    for index in 0..300u64 {
        let raw = if (150..153).contains(&index) {
            18_356
        } else if index % 2 == 0 {
            400
        } else {
            401
        };
        samples.push(PiezoSample {
            device_us: 500_000 + index * 10_000,
            raw,
            host_mono_ns: 9_000_000_000 + index * 10_000_000,
        });
    }
    recorder
        .submit_piezo(Arc::new(PiezoBatch {
            samples: samples.clone(),
        }))
        .unwrap();
    let receipt = recorder.finish().unwrap();
    assert_eq!(receipt.piezo_samples_written, 300);
    run_to_rrd(&source, &output, DisplayCoverage::default())
        .expect("write observation RRD with piezo channel");
    let chunks = decode(&output);
    let entity = EntityPath::from("piezo/voltage_mv");
    let mut rows: Vec<(i64, f64)> = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        let timeline = chunk
            .timelines()
            .values()
            .find(|column| column.name() == "piezo_device_time_us")
            .expect("piezo timeline");
        for (row, time) in timeline.times_raw().iter().copied().enumerate() {
            let values = chunk
                .component_batch::<rerun::components::Scalar>(
                    rerun::Scalars::descriptor_scalars().component,
                    row,
                )
                .unwrap()
                .unwrap();
            rows.push((time, values.first().map_or(0.0, |value| value.0.0)));
        }
    }
    rows.sort_by_key(|row| row.0);
    assert_eq!(rows.len(), 300);
    assert_eq!(rows[0].0, 500_000);
    assert!((rows[0].1 - 20.149).abs() < 0.01);
    assert!((rows[150].1 - 924.31).abs() < 0.1);
    assert!(text(&chunks, "piezo/status").contains("300 piezo samples"));
    assert!(text(&chunks, "piezo/status").contains("clock_alignment_status=cross_modal"));
    let alignment = text(&chunks, "piezo/clock_alignment");
    assert!(alignment.contains("clock_alignment_status=cross_modal"));
    assert!(alignment.contains("cross_modal_clock_alignment=true"));
    assert!(alignment.contains("piezo_sample_pair="));
    assert!(text(&chunks, "piezo/onsets").contains("2000000"));
}

#[test]
fn inspection_image_interval_bounds_frames_for_long_recordings() {
    assert_eq!(
        image_interval_us(display::WINDOW_US * 2 + 2),
        display::WINDOW_US
    );
    assert_eq!(image_interval_us(45_600_000), 1_450_000);
    let interval = image_interval_us(600_000_000);
    assert!(interval >= 600_000_000 / 32);
    assert!(600_000_000 / interval <= 32);
}

#[test]
fn overview_stride_grows_only_when_the_recording_exceeds_display_capacity() {
    assert_eq!(capacity_safe_stride(1_000), OVERVIEW_STRIDE);
    assert_eq!(
        capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE),
        OVERVIEW_STRIDE
    );
    assert_eq!(
        capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE + 1),
        OVERVIEW_STRIDE + 1
    );
    assert_eq!(
        capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * 1_000),
        1_000
    );
    let scratch = Scratch::new();
    let source = scratch.0.join("overview-stats.mcap");
    fixture(&source, 1_001, false);
    assert_eq!(
        source_statistics(&source)
            .and_then(|statistics| statistics.metadata)
            .and_then(|metadata| metadata.get("events_total").cloned()),
        Some("1001".into())
    );
    assert!(
        source_statistics(&source)
            .map(|statistics| statistics.event_upper_bound)
            .unwrap_or(0)
            >= 1_001
    );
    assert_eq!(
        capacity_safe_overview(&source, DisplayCoverage::default()).stride,
        OVERVIEW_STRIDE
    );
    let selected = DisplayCoverage {
        start_us: 1_000_000,
        end_us_exclusive: 1_000_100,
        stride: 1,
        ..DisplayCoverage::default()
    };
    assert_eq!(capacity_safe_overview(&source, selected), selected);
}

#[test]
fn cursor_positioned_overview_uses_validated_total_to_bound_capacity() {
    let scratch = Scratch::new();
    let source = scratch.0.join("cursor-overview.mcap");
    let events_total = MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE + 1;
    statistics_fixture(&source, &events_total.to_string());
    let cursor = DisplayCoverage {
        start_us: 14_239_330,
        end_us_exclusive: u128::from(u64::MAX) + 1,
        stride: OVERVIEW_STRIDE,
        ..DisplayCoverage::default()
    };
    let adjusted = capacity_safe_overview(&source, cursor);
    assert_eq!(adjusted.start_us, cursor.start_us);
    assert_eq!(adjusted.end_us_exclusive, cursor.end_us_exclusive);
    assert_eq!(adjusted.stride, OVERVIEW_STRIDE + 1);
    assert!(
        events_total.div_ceil(adjusted.stride) <= MAX_DISPLAYED_EVENTS_PER_POLARITY,
        "automatic overview stride must stay inside the display capacity"
    );
    assert!(expects_sensor_timeline(&source));
    let selected = DisplayCoverage {
        start_us: 1_000_000,
        end_us_exclusive: 2_000_000,
        stride: 1,
        ..DisplayCoverage::default()
    };
    assert_eq!(capacity_safe_overview(&source, selected), selected);
    let bounded_overview = DisplayCoverage {
        start_us: 1_000_000,
        end_us_exclusive: 2_000_000,
        stride: OVERVIEW_STRIDE,
        ..DisplayCoverage::default()
    };
    assert_eq!(
        capacity_safe_overview(&source, bounded_overview),
        bounded_overview
    );

    let empty = scratch.0.join("empty-statistics.mcap");
    statistics_fixture(&empty, "0");
    assert!(!expects_sensor_timeline(&empty));
    assert_eq!(
        capacity_safe_overview(&empty, DisplayCoverage::default()).stride,
        OVERVIEW_STRIDE
    );
}

#[test]
fn importer_headless_rrd_refuses_to_overwrite_an_existing_output() {
    let scratch = Scratch::new();
    let source = scratch.0.join("existing-output.mcap");
    let output = scratch.0.join("existing-output.rrd");
    fixture(&source, 2, false);
    fs::write(&output, b"keep").unwrap();
    let error = run_to_rrd(&source, &output, DisplayCoverage::default())
        .expect_err("existing output must be refused");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(fs::read(&output).unwrap(), b"keep");
}
