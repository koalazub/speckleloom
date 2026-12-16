use super::*;
use rerun::{Points3D, Transform3D, ViewCoordinates};
use sha2::{Digest, Sha256};

#[test]
fn importer_cancels_between_batches_when_the_selected_interval_has_no_records() {
    let scratch = Scratch::new();
    let source = scratch.0.join("cancel-empty-selection.mcap");
    fixture(&source, 200_001, true);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let coverage = DisplayCoverage {
        start_us: 9_000_000,
        end_us_exclusive: 9_000_100,
        stride: 1,
        ..DisplayCoverage::default()
    };
    let (rec, _storage) = rerun::RecordingStreamBuilder::new("prime-cancellation-cache")
        .memory()
        .unwrap();
    stream_source(&source, rec, coverage).unwrap();
    let (rec, storage) = rerun::RecordingStreamBuilder::new("cancel-empty-selection")
        .memory()
        .unwrap();
    let mut checkpoints = 0;
    let error = stream_source_while(&source, rec, coverage, || {
        checkpoints += 1;
        checkpoints < 4
    })
    .unwrap_err();
    assert!(error.contains("owning Rerun Viewer closed"), "{error}");
    assert_eq!(checkpoints, 4);
    let chunks = storage
        .take()
        .into_iter()
        .filter_map(|message| match message {
            LogMsg::ArrowMsg(_, arrow) => Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
    assert!(!text(&chunks, "recording/integrity").contains("Complete source scan"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_descriptive_views_count_unsampled_events_and_preserve_recency_values() {
    let scratch = Scratch::new();
    let source = scratch.0.join("inspection.mcap");
    let output = scratch.0.join("inspection.rrd");
    fixture(&source, display::WINDOW_US * 2 + 2, false);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new("descriptive-inspection-test")
        .save(&output)
        .unwrap();
    stream_source(&source, rec, DisplayCoverage::default()).unwrap();
    let chunks = decode(&output);
    let first_complete_time = 1_000_000 + display::WINDOW_US as i64 - 1;
    let total = scalars(&chunks, "events/inspection/counts/total");
    assert!(total.contains(&(first_complete_time, Some(display::WINDOW_US as f64))));
    assert!(
        scalars(&chunks, "events/inspection/rates/total")
            .contains(&(first_complete_time, Some(1_000_000.0)))
    );
    for polarity in ["on", "off"] {
        assert!(
            scalars(&chunks, &format!("events/inspection/counts/{polarity}"))
                .contains(&(first_complete_time, Some((display::WINDOW_US / 2) as f64)))
        );
    }
    assert!(
        scalars(&chunks, "events/inspection/window_complete")
            .contains(&(first_complete_time, Some(1.0)))
    );
    let activity_images = images(&chunks, "events/inspection/activity");
    let pixels = &activity_images
        .iter()
        .find(|row| row.0 == first_complete_time)
        .unwrap()
        .1;
    let actual = pixels
        .as_chunks::<1>()
        .0
        .iter()
        .map(|bytes| u8::from_ne_bytes(*bytes))
        .collect::<Vec<_>>();
    let mut expected = vec![0_u64; 12];
    let mut last = [None; 12];
    for index in 0..display::WINDOW_US {
        let cell = (index % 3 * 4 + index % 4) as usize;
        expected[cell] += 1;
        last[cell] = Some(index);
    }
    assert_eq!(
        actual.iter().filter(|value| **value > 0).count(),
        expected.iter().filter(|value| **value > 0).count()
    );
    for (actual, expected) in actual.iter().zip(&expected) {
        assert_eq!(*actual > 0, *expected > 0);
    }
    assert!(actual.contains(&255));
    let ages = images(&chunks, "events/inspection/age_ms");
    let age_pixels = &ages
        .iter()
        .find(|row| row.0 == first_complete_time)
        .unwrap()
        .1;
    let actual_age = age_pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_ne_bytes(*bytes))
        .collect::<Vec<_>>();
    let expected_age = last.map(|index| (display::WINDOW_US - 1 - index.unwrap()) as f32 / 1000.0);
    assert_eq!(actual_age, expected_age);
    assert!(text(&chunks, "recording/display").contains("Counts include every decoded event"));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_logs_bounded_full_resolution_event_frames_surfaces_voxels_maps_and_trigger_windows() {
    let scratch = Scratch::new();
    let source = scratch.0.join("neuromorphic-visuals.mcap");
    let output = scratch.0.join("neuromorphic-visuals.rrd");
    fixture(&source, 5, true);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new("neuromorphic-visuals-test")
        .save(&output)
        .unwrap();
    stream_source(&source, rec, DisplayCoverage::default()).unwrap();
    let chunks = decode(&output);
    let on = images(&chunks, "events/frames/on");
    assert!(!on.is_empty());
    assert!(on.iter().all(|(_, buffer)| buffer.len() == 12));
    let polarity = images(&chunks, "events/frames/polarity");
    assert!(!polarity.is_empty());
    assert!(polarity.iter().all(|(_, buffer)| buffer.len() == 36));
    for path in [
        "events/frames/off",
        "events/surface/on",
        "events/surface/off",
        "events/surface/combined",
        "events/voxel/map",
        "events/voxel/tensor",
        "events/maps/age_ms",
        "events/maps/density",
        "events/maps/rate_hz",
        "events/trigger_windows/000/xy_time",
    ] {
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.entity_path().to_string() == format!("/{path}")),
            "missing importer visualization entity {path}"
        );
    }
    let frame_status = text(&chunks, "events/frames");
    assert!(
        frame_status.contains("full_resolution=true"),
        "{frame_status}"
    );
    let voxel_status = text(&chunks, "events/voxel/status");
    assert!(voxel_status.contains("bins=8"), "{voxel_status}");
    assert!(
        voxel_status.contains("tensor_shape=8×3×4"),
        "{voxel_status}"
    );
    let trigger_status = text(&chunks, "events/trigger_windows/000/status");
    assert!(
        trigger_status.contains("trigger_sensor_time_us=1000001"),
        "{trigger_status}"
    );
    let final_status = text(&chunks, "events/visuals/status");
    assert!(final_status.contains("FINAL"), "{final_status}");
    assert!(
        final_status.contains("soft_budget_bytes="),
        "{final_status}"
    );
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}

#[test]
fn importer_selected_partial_bins_do_not_publish_complete_rates_or_zero_unseen_age() {
    let scratch = Scratch::new();
    let source = scratch.0.join("selected.mcap");
    let output = scratch.0.join("selected.rrd");
    fixture_with_spacing(&source, 4, false, display::WINDOW_US / 2);
    let rec = RecordingStreamBuilder::new("partial-inspection-test")
        .save(&output)
        .unwrap();
    let start_us = 1_000_000 + display::WINDOW_US / 2;
    let end_us = start_us + display::WINDOW_US;
    stream_source(
        &source,
        rec,
        DisplayCoverage {
            start_us,
            end_us_exclusive: u128::from(end_us),
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .unwrap();
    let chunks = decode(&output);
    let rates = scalars(&chunks, "events/inspection/rates/total");
    assert!(!rates.is_empty());
    assert!(rates.iter().all(|(_, value)| value.is_none()));
    assert!(
        scalars(&chunks, "events/inspection/window_complete")
            .iter()
            .all(|(_, value)| *value == Some(0.0))
    );
    assert!(
        scalars(&chunks, "events/inspection/counts/total")
            .contains(&((start_us + display::WINDOW_US / 2) as i64, Some(1.0)))
    );
    let age = images(&chunks, "events/inspection/age_ms");
    let first = &age.iter().find(|row| row.0 == start_us as i64).unwrap().1;
    let values = first
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_ne_bytes(*bytes))
        .collect::<Vec<_>>();
    assert_eq!(values.iter().filter(|age| age.is_nan()).count(), 11);
    assert_eq!(values.iter().filter(|age| **age == 0.0).count(), 1);
    let raw = points(&chunks, "events/raw/plane/on").len()
        + points(&chunks, "events/raw/plane/off").len();
    assert_eq!(raw, 2);
}

#[test]
fn importer_source_reference_preserves_identity_and_cleans_up_without_copying() {
    use std::os::unix::fs::MetadataExt;

    let scratch = Scratch::new();
    let source = scratch.0.join("original.mcap");
    fixture(&source, 5, true);
    let original = fs::read(&source).unwrap();
    let reference = SourceReference::new(&source).unwrap();
    let path = reference.0.clone();
    assert_eq!(path.extension().unwrap(), "prophesee");
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_eq!(
        fs::read_link(&path).unwrap(),
        source.canonicalize().unwrap()
    );
    assert_eq!(
        fs::metadata(&path).unwrap().ino(),
        fs::metadata(&source).unwrap().ino()
    );
    assert_eq!(
        source_application_id(&path).unwrap(),
        source_application_id(&source).unwrap()
    );
    drop(reference);
    assert!(!path.exists());
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn importer_source_reference_missing_input_does_not_create_a_link() {
    let scratch = Scratch::new();
    assert!(SourceReference::new(&scratch.0.join("missing.mcap")).is_err());
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
}

#[test]
fn importer_exact_selected_window_preserves_clock_coordinates_polarity_and_triggers() {
    let scratch = Scratch::new();
    let source = scratch.0.join("source.mcap");
    let output = scratch.0.join("observations.rrd");
    fixture(&source, 5, true);
    let before = Sha256::digest(fs::read(&source).unwrap());
    let rec = RecordingStreamBuilder::new(
        rerun::ApplicationId::try_new(source_application_id(&source).unwrap()).unwrap(),
    )
    .save(&output)
    .unwrap();
    stream_source(
        &source,
        rec,
        DisplayCoverage {
            start_us: 1_000_001,
            end_us_exclusive: 1_000_005,
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .unwrap();
    let activations = decode_messages(&output)
        .into_iter()
        .filter_map(|message| match message {
            LogMsg::BlueprintActivationCommand(command) => Some(command),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(activations.len(), 1);
    assert_eq!(
        activations[0].blueprint_id.application_id().to_string(),
        source_application_id(&source).unwrap()
    );
    let chunks = decode(&output);
    assert_eq!(
        points(&chunks, "events/raw/plane/on"),
        vec![(1_000_002, [2.0, 2.0]), (1_000_004, [0.0, 1.0])]
    );
    assert_eq!(
        points(&chunks, "events/raw/plane/off"),
        vec![(1_000_001, [1.0, 1.0]), (1_000_003, [3.0, 0.0])]
    );
    let xy = chunks
        .iter()
        .filter(|chunk| {
            let path = chunk.entity_path().to_string();
            path == "/events/raw/xy_time/on" || path == "/events/raw/xy_time/off"
        })
        .map(|chunk| {
            (0..chunk.num_rows())
                .map(|row| {
                    chunk
                        .component_batch::<rerun::components::Position3D>(
                            Points3D::descriptor_positions().component,
                            row,
                        )
                        .and_then(Result::ok)
                        .map_or(0, |positions| positions.len())
                })
                .sum::<usize>()
        })
        .sum::<usize>();
    assert_eq!(xy, 4);
    let entity = EntityPath::from("events/raw/xy_time/on");
    let mut spatial_rows = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        let timeline = chunk
            .timelines()
            .values()
            .find(|column| column.name() == SENSOR_MICROSECONDS)
            .unwrap();
        for (row, timestamp) in timeline.times_raw().iter().copied().enumerate() {
            for point in chunk
                .component_batch::<rerun::components::Position3D>(
                    Points3D::descriptor_positions().component,
                    row,
                )
                .unwrap()
                .unwrap()
            {
                spatial_rows.push((timestamp, point.0.0));
            }
        }
    }
    spatial_rows.sort_by_key(|row| row.0);
    assert_eq!(
        spatial_rows,
        vec![
            (1_000_002, [2.0, 2.0, 0.002]),
            (1_000_004, [0.0, 1.0, 0.004])
        ]
    );
    let has_rdf = chunks
        .iter()
        .filter(|chunk| chunk.entity_path() == &EntityPath::from("events/raw/xy_time"))
        .any(|chunk| {
            chunk
                .component_batch::<rerun::components::ViewCoordinates>(
                    ViewCoordinates::descriptor_xyz().component,
                    0,
                )
                .and_then(Result::ok)
                .is_some_and(|coords| {
                    coords.first().copied() == Some(rerun::components::ViewCoordinates::RDF)
                })
        });
    assert!(has_rdf, "missing RDF ViewCoordinates on events/raw/xy_time");
    assert!(
        chunks.iter().any(|chunk| {
            chunk.entity_path() == &EntityPath::from("events/raw/plane/sensor_frame")
        }),
        "missing 2D sensor frame outline"
    );
    assert!(
        chunks.iter().any(|chunk| {
            chunk.entity_path() == &EntityPath::from("events/raw/xy_time/sensor_frame")
        }),
        "missing 3D sensor frame rings"
    );
    assert!(
        chunks
            .iter()
            .any(|chunk| { chunk.entity_path() == &EntityPath::from("events/raw/cursor_frame") }),
        "missing 3D cursor sensor frame at z=0"
    );
    let has_cursor_transform = chunks
        .iter()
        .filter(|chunk| chunk.entity_path() == &EntityPath::from("events/raw/xy_time"))
        .any(|chunk| {
            chunk
                .components()
                .get(Transform3D::descriptor_translation().component)
                .is_some()
        });
    assert!(
        has_cursor_transform,
        "missing cursor-centering Transform3D on events/raw/xy_time"
    );
    assert!(
        chunks.iter().any(|chunk| {
            chunk.entity_path() == &EntityPath::from("events/raw/xy_time/trigger_planes")
        }),
        "missing 3D trigger planes"
    );
    let min_sensor_us = chunks
        .iter()
        .filter_map(|chunk| {
            chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_MICROSECONDS)
                .and_then(|column| column.times_raw().iter().copied().min())
        })
        .min()
        .unwrap();
    assert_eq!(min_sensor_us, 1_000_001);
    let messages = decode_messages(&output);
    let first_sensor_chunk_index = messages
        .iter()
        .position(|message| match message {
            LogMsg::ArrowMsg(_, arrow) => rerun::log::Chunk::from_arrow_msg(arrow)
                .ok()
                .is_some_and(|chunk| {
                    chunk
                        .timelines()
                        .values()
                        .any(|column| column.name() == SENSOR_TIMELINE)
                }),
            _ => false,
        })
        .expect("sensor_time chunk must be present");
    let activation_index = messages
        .iter()
        .position(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
        .expect("blueprint activation must be present");
    assert!(
        first_sensor_chunk_index < activation_index,
        "first sensor_time chunk ({first_sensor_chunk_index}) must precede blueprint activation ({activation_index})"
    );
    use rerun::datatypes::{TimeInt, TimeRangeBoundary};
    use rerun::external::re_sdk_types::blueprint::{
        archetypes::VisibleTimeRanges, components::VisibleTimeRange,
    };
    let mut visible_ranges = Vec::new();
    for chunk in chunks.iter().filter(|chunk| {
        chunk
            .entity_path()
            .to_string()
            .ends_with("/VisibleTimeRanges")
    }) {
        let ranges = chunk
            .component_batch::<VisibleTimeRange>(
                VisibleTimeRanges::descriptor_ranges().component,
                0,
            )
            .unwrap()
            .unwrap();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].0.timeline.as_str(), SENSOR_TIMELINE);
        visible_ranges.push((ranges[0].0.range.start, ranges[0].0.range.end));
    }
    assert_eq!(visible_ranges.len(), 3);
    assert_eq!(
        visible_ranges
            .iter()
            .filter(|&&(start, end)| {
                start == TimeRangeBoundary::CursorRelative(TimeInt(-RAW_PLANE_TRAIL_NS))
                    && end == TimeRangeBoundary::CursorRelative(TimeInt(0))
            })
            .count(),
        1
    );
    assert_eq!(
        visible_ranges
            .iter()
            .filter(|&&(start, end)| {
                start == TimeRangeBoundary::CursorRelative(TimeInt(-SPACE_TIME_HALF_WINDOW_NS))
                    && end == TimeRangeBoundary::CursorRelative(TimeInt(SPACE_TIME_HALF_WINDOW_NS))
            })
            .count(),
        2
    );
    assert!(
        text(&chunks, "triggers/raw/edges").contains("sensor_time_us=1000001 id=7 rising=true")
    );
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    assert!(text(&chunks, "recording/integrity").contains("Complete source scan"));
}

#[test]
fn importer_empty_interval_blueprint_omits_missing_sensor_timeline() {
    let scratch = Scratch::new();
    let source = scratch.0.join("empty-interval.mcap");
    let output = scratch.0.join("empty-interval.rrd");
    fixture(&source, 5, true);
    let rec = RecordingStreamBuilder::new("empty-interval-test")
        .save(&output)
        .unwrap();
    stream_source(
        &source,
        rec,
        DisplayCoverage {
            start_us: 1,
            end_us_exclusive: 2,
            stride: 1,
            ..DisplayCoverage::default()
        },
    )
    .unwrap();
    let chunks = decode(&output);
    assert_eq!(
        chunks
            .iter()
            .filter(|chunk| chunk
                .entity_path()
                .to_string()
                .ends_with("/VisibleTimeRanges"))
            .count(),
        0
    );
    assert_eq!(
        chunks
            .iter()
            .filter(|chunk| chunk.entity_path() == &EntityPath::from("time_panel"))
            .count(),
        0
    );
    let activations = decode_messages(&output)
        .into_iter()
        .filter(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
        .count();
    assert_eq!(activations, 1);
}
