use super::frames::{TriggerWindow, log_scaled, surface_value};
use super::plan::{MAX_EVENT_FRAMES, MIN_FRAME_CADENCE_US, VOXEL_BINS};
use super::*;
use rerun::{Tensor, VoxelGridMap, datatypes::TensorBuffer};

fn geometry(width: u32, height: u32) -> DeviceGeometry {
    DeviceGeometry { width, height }
}

#[test]
fn plan_bounds_long_recordings_and_spatial_grids() {
    let plan = VisualPlan::new(geometry(1280, 720), 3_600_000_000, 64 * 1024 * 1024).unwrap();
    assert!(plan.cadence_us >= MIN_FRAME_CADENCE_US);
    assert!(plan.frames_planned_max <= MAX_EVENT_FRAMES);
    assert_eq!(plan.voxel_width, 160);
    assert_eq!(plan.voxel_height, 90);
    assert_eq!(plan.map_width, 640);
    assert_eq!(plan.map_height, 360);
    assert!(plan.surface_tau_us >= 10_000 && plan.surface_tau_us <= 100_000);
}

#[test]
fn plan_rejects_oversized_geometry_and_zero_budget() {
    assert!(VisualPlan::new(geometry(2000, 1000), 1, 1).is_err());
    assert!(VisualPlan::new(geometry(4, 3), 1, 0).is_err());
}

#[test]
fn log_scaling_and_time_surface_are_monotonic_and_bounded() {
    assert_eq!(log_scaled(0, 10), 0);
    assert_eq!(log_scaled(10, 10), 255);
    assert!(log_scaled(1, 10) < log_scaled(5, 10));
    assert_eq!(surface_value(1_000, u64::MAX, 10_000.0), 0);
    assert_eq!(surface_value(1_000, 1_000, 10_000.0), 255);
    let decayed = surface_value(11_000, 1_000, 10_000.0);
    assert!(decayed > 0 && decayed < 255);
}

#[test]
fn trigger_sampling_respects_the_point_limit() {
    let mut window = TriggerWindow::new(0, 1_000, 7);
    for index in 0..20_000_u64 {
        window.push(
            NativeEvent {
                t_us: 1_000 + index,
                x: (index % 4) as u16,
                y: (index % 3) as u16,
                on: index % 2 == 0,
            },
            512,
        );
    }
    assert_eq!(window.samples.len(), 512);
    assert_eq!(window.seen, 20_000);
}

#[test]
fn retained_budget_tracks_full_resolution_and_voxel_state() {
    let small = retained_budget_bytes(12);
    let large = retained_budget_bytes(1_000_000);
    assert!(large > small);
    assert!(large < 128 * 1024 * 1024);
}

fn decoded_chunks(storage: rerun::sink::MemorySinkStorage) -> Vec<rerun::log::Chunk> {
    storage
        .take()
        .into_iter()
        .filter_map(|message| match message {
            rerun::log::LogMsg::ArrowMsg(_, arrow) => {
                Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap())
            }
            _ => None,
        })
        .collect()
}

fn entity_chunks<'a>(chunks: &'a [rerun::log::Chunk], path: &str) -> Vec<&'a rerun::log::Chunk> {
    let entity = rerun::external::re_log_types::EntityPath::from(path);
    chunks
        .iter()
        .filter(|chunk| chunk.entity_path() == &entity)
        .collect()
}

fn text_rows(chunks: &[rerun::log::Chunk], path: &str) -> String {
    let mut text = String::new();
    for chunk in entity_chunks(chunks, path) {
        for row in 0..chunk.num_rows() {
            for value in chunk
                .component_batch::<rerun::components::Text>(
                    rerun::TextLog::descriptor_text().component,
                    row,
                )
                .unwrap()
                .unwrap()
            {
                text.push_str(&value.0);
                text.push('\n');
            }
        }
    }
    text
}

fn image_buffer_lengths(chunks: &[rerun::log::Chunk], path: &str) -> Vec<usize> {
    let mut lengths = Vec::new();
    for chunk in entity_chunks(chunks, path) {
        for row in 0..chunk.num_rows() {
            for buffer in chunk
                .component_batch::<rerun::components::ImageBuffer>(
                    rerun::Image::descriptor_buffer().component,
                    row,
                )
                .unwrap()
                .unwrap()
            {
                lengths.push(buffer.0.0.len());
            }
        }
    }
    lengths
}

fn point_rows(chunks: &[rerun::log::Chunk], path: &str) -> usize {
    entity_chunks(chunks, path)
        .iter()
        .map(|chunk| chunk.num_rows())
        .sum()
}

#[test]
fn visualizer_logs_the_full_contract_and_finishes_with_limits() {
    let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-contract")
        .memory()
        .unwrap();
    let geometry = geometry(4, 2);
    let plan = VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap();
    let mut visuals = EventVisualizer::new(
        geometry,
        plan,
        VisualClock::RelativeSequence("sensor_time_rel_us"),
        Some(0),
    )
    .unwrap();
    visuals.log_static_info(&rec, "unit fixture").unwrap();
    for event in [
        NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 5_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 15_000,
            x: 2,
            y: 1,
            on: true,
        },
    ] {
        visuals.receive_event(&rec, event).unwrap();
        if event.t_us == 5_000 {
            visuals.receive_trigger(&rec, 12_000, 7, true).unwrap();
        }
    }
    let summary = visuals.finish(&rec, Some(25_000), None).unwrap();
    assert_eq!(summary.frames_logged, 2);
    assert_eq!(summary.voxel_frames_logged, 2);
    assert_eq!(summary.trigger_windows_logged, 1);
    assert_eq!(summary.trigger_points_logged, 2);
    assert_eq!(summary.cutoff, None);
    let chunks = decoded_chunks(storage);
    for path in [
        "events/frames/on",
        "events/frames/off",
        "events/frames/polarity",
        "events/surface/on",
        "events/surface/off",
        "events/surface/combined",
        "events/voxel/map",
        "events/voxel/tensor",
        "events/maps/age_ms",
        "events/maps/density",
        "events/maps/rate_hz",
        "events/trigger_windows/000/xy_time",
        "events/trigger_windows/000/trigger_plane",
        "events/visuals/status",
    ] {
        assert!(
            !entity_chunks(&chunks, path).is_empty(),
            "missing visualization entity {path}"
        );
    }
    assert_eq!(
        image_buffer_lengths(&chunks, "events/frames/on"),
        vec![8, 8]
    );
    assert_eq!(
        image_buffer_lengths(&chunks, "events/frames/polarity"),
        vec![24, 24]
    );
    assert!(point_rows(&chunks, "events/trigger_windows/000/xy_time") >= 1);
    let status = text_rows(&chunks, "events/visuals/status");
    assert!(status.contains("FINAL"), "{status}");
    assert!(status.contains("cutoff=not reached"), "{status}");
    let frame_status = text_rows(&chunks, "events/frames");
    assert!(
        frame_status.contains("full_resolution=true"),
        "{frame_status}"
    );
    let trigger_status = text_rows(&chunks, "events/trigger_windows/000/status");
    assert!(
        trigger_status.contains("trigger_sensor_time_us=12000"),
        "{trigger_status}"
    );
    assert!(trigger_status.contains("partial=false"), "{trigger_status}");
}

#[test]
fn sensor_time_zero_is_treated_as_an_observed_event() {
    let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-time-zero")
        .memory()
        .unwrap();
    let geometry = geometry(1, 1);
    let plan = VisualPlan::new(geometry, 10_000, 64 * 1024 * 1024).unwrap();
    let mut visuals = EventVisualizer::new(
        geometry,
        plan,
        VisualClock::RelativeSequence("sensor_time_rel_us"),
        None,
    )
    .unwrap();
    visuals
        .receive_event(
            &rec,
            NativeEvent {
                t_us: 0,
                x: 0,
                y: 0,
                on: true,
            },
        )
        .unwrap();
    let summary = visuals.finish(&rec, Some(1_000), None).unwrap();
    assert_eq!(summary.frames_logged, 1);
    assert_eq!(summary.surface_frames_logged, 1);
    let chunks = decoded_chunks(storage);
    let surfaces = image_buffer_lengths(&chunks, "events/surface/on");
    assert_eq!(surfaces, vec![1]);
    let mut surface_value = 0_u8;
    for chunk in entity_chunks(&chunks, "events/surface/on") {
        let buffer = chunk
            .component_batch::<rerun::components::ImageBuffer>(
                rerun::Image::descriptor_buffer().component,
                0,
            )
            .unwrap()
            .unwrap();
        surface_value = buffer[0].0.0[0];
    }
    assert!(surface_value > 0, "surface value was {surface_value}");
}

#[test]
fn visualizer_budget_cutoff_stops_further_image_generation() {
    let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-cutoff")
        .memory()
        .unwrap();
    let geometry = geometry(4, 2);
    let plan = VisualPlan::new(geometry, 40_000, 1).unwrap();
    let mut visuals = EventVisualizer::new(
        geometry,
        plan,
        VisualClock::RelativeSequence("sensor_time_rel_us"),
        Some(0),
    )
    .unwrap();
    for index in 0..100_u64 {
        visuals
            .receive_event(
                &rec,
                NativeEvent {
                    t_us: 1_000 + index * 100,
                    x: (index % 4) as u16,
                    y: (index % 2) as u16,
                    on: index.is_multiple_of(2),
                },
            )
            .unwrap();
    }
    let summary = visuals.finish(&rec, Some(20_000), None).unwrap();
    assert!(summary.cutoff.is_some());
    assert_eq!(summary.frames_logged, 1);
    assert_eq!(summary.voxel_frames_logged, 0);
    assert_eq!(summary.surface_frames_logged, 0);
    assert_eq!(summary.map_frames_logged, 0);
    let chunks = decoded_chunks(storage);
    let status = text_rows(&chunks, "events/visuals/status");
    assert!(
        status.contains("cutoff=visual soft budget reached"),
        "{status}"
    );
    assert!(entity_chunks(&chunks, "events/voxel/map").is_empty());
}

#[test]
fn visualizer_trigger_window_clips_dense_events_and_reports_it() {
    let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-trigger-clip")
        .memory()
        .unwrap();
    let geometry = geometry(4, 2);
    let plan = VisualPlan {
        max_trigger_points: 64,
        ..VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap()
    };
    let mut visuals = EventVisualizer::new(
        geometry,
        plan,
        VisualClock::RelativeSequence("sensor_time_rel_us"),
        Some(0),
    )
    .unwrap();
    visuals.receive_trigger(&rec, 10_000, 3, true).unwrap();
    for index in 0..1_000_u64 {
        visuals
            .receive_event(
                &rec,
                NativeEvent {
                    t_us: 9_000 + index,
                    x: (index % 4) as u16,
                    y: (index % 2) as u16,
                    on: index.is_multiple_of(2),
                },
            )
            .unwrap();
    }
    let summary = visuals.finish(&rec, Some(20_000), None).unwrap();
    assert_eq!(summary.trigger_windows_logged, 1);
    assert_eq!(summary.trigger_points_logged, 64);
    let chunks = decoded_chunks(storage);
    let status = text_rows(&chunks, "events/trigger_windows/000/status");
    assert!(status.contains("clipped=true"), "{status}");
    assert!(status.contains("sampled_points=64"), "{status}");
}

#[test]
fn voxel_volume_populates_all_time_bins_and_sets_rdf_view_coordinates() {
    let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-voxel-bins")
        .memory()
        .unwrap();
    let geometry = geometry(1280, 720);
    let plan = VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap();
    let mut visuals = EventVisualizer::new(
        geometry,
        plan,
        VisualClock::RelativeSequence("sensor_time_rel_us"),
        Some(0),
    )
    .unwrap();
    visuals.log_static_info(&rec, "voxel-bins-fixture").unwrap();
    for bin in 0..VOXEL_BINS {
        let t_us = (bin as u64) * (plan.cadence_us / VOXEL_BINS as u64) + 100;
        visuals
            .receive_event(
                &rec,
                NativeEvent {
                    t_us,
                    x: (bin as u16) * 16,
                    y: (bin as u16) * 8,
                    on: bin % 2 == 0,
                },
            )
            .unwrap();
    }
    visuals.finish(&rec, Some(plan.cadence_us), None).unwrap();
    let chunks = decoded_chunks(storage);
    let mut z_bins = std::collections::BTreeSet::new();
    let mut voxel_sizes = Vec::new();
    for chunk in entity_chunks(&chunks, "events/voxel/map") {
        if let Some(Ok(indices)) = chunk.component_batch::<rerun::components::VoxelIndex>(
            VoxelGridMap::descriptor_voxel_indices().component,
            0,
        ) {
            for index in indices {
                z_bins.insert(index.0.0[2]);
            }
        }
        if let Some(Ok(sizes)) = chunk.component_batch::<rerun::components::VoxelSize>(
            VoxelGridMap::descriptor_voxel_size().component,
            0,
        ) {
            for size in sizes {
                voxel_sizes.push(size.0.0);
            }
        }
    }
    let expected_bins: std::collections::BTreeSet<i32> = (0..VOXEL_BINS as i32).collect();
    assert_eq!(z_bins, expected_bins);
    assert_eq!(voxel_sizes.len(), 1);
    assert_eq!(voxel_sizes[0][0], plan.voxel_cell_size as f32);
    assert_eq!(voxel_sizes[0][1], plan.voxel_cell_size as f32);
    assert!(
        (voxel_sizes[0][2] - (plan.cadence_us as f32 / VOXEL_BINS as f32 / 1000.0)).abs() < 1e-4
    );
    let mut tensor_checked = false;
    for chunk in entity_chunks(&chunks, "events/voxel/tensor") {
        if let Some(Ok(tensors)) = chunk.component_batch::<rerun::components::TensorData>(
            Tensor::descriptor_data().component,
            0,
        ) {
            for tensor in tensors {
                assert_eq!(
                    tensor.0.shape,
                    vec![
                        VOXEL_BINS as u64,
                        plan.voxel_height as u64,
                        plan.voxel_width as u64,
                    ]
                );
                assert_eq!(
                    tensor.0.names,
                    Some(vec!["time_bin".into(), "height".into(), "width".into()])
                );
                let TensorBuffer::U16(values) = &tensor.0.buffer else {
                    panic!("expected u16 voxel tensor");
                };
                let cells = plan.voxel_cells();
                for bin in 0..VOXEL_BINS {
                    let slice = &values[bin * cells..(bin + 1) * cells];
                    assert!(
                        slice.iter().any(|&count| count > 0),
                        "voxel tensor time_bin {bin} was empty"
                    );
                }
                tensor_checked = true;
            }
        }
    }
    assert!(tensor_checked, "missing events/voxel/tensor data");
    for path in ["events/voxel/map", "events/trigger_windows"] {
        let has_rdf = entity_chunks(&chunks, path).into_iter().any(|chunk| {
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
        assert!(has_rdf, "missing RDF ViewCoordinates on {path}");
    }
}
