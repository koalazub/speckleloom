use super::model::{ReplayParameterError, ReplayRangeError, ReplaySnapshotError};
use super::*;
use event_filters::{FilterError, FilterKind, PlaybackSelectionError};
use gpui::TestAppContext;

fn fake_rerun_application(label: &str) -> (PathBuf, PathBuf) {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "pcap-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let application = root.join("Rerun.app");
    let executable = application.join("Contents/MacOS/Rerun");
    std::fs::create_dir_all(executable.parent().expect("executable parent"))
        .expect("create fake Rerun directory");
    crate::install_test_child(&executable);
    (root, application)
}

fn snapshot() -> ReplayAnalysisSnapshot {
    ReplayAnalysisSnapshot {
        timeline: ReplayTimelineDescriptor {
            source_path: PathBuf::from("/recordings/source.mcap"),
            sensor_time_range: SensorTimeBounds::new(100, 300)
                .expect("replay analysis test fixture"),
            cursor_us: 200,
            playing: false,
            playback_loop: false,
            playback: PlaybackSelection::Empty,
            previous_step_target_us: Some(180),
            next_step_target_us: Some(220),
            geometry: SensorGeometry::new(1280, 720).expect("replay analysis test fixture"),
            rate: DEFAULT_PLAYBACK_RATE,
            activity_on: Vec::new(),
            activity_off: Vec::new(),
        },
        filters: ReplayFilterChain::empty(),
        filters_bypassed: false,
        filter_counts: None,
    }
}

#[test]
fn replay_domain_types_and_constants_are_the_shared_event_filters_contract() {
    use std::any::TypeId;
    assert_eq!(
        TypeId::of::<PlaybackSelection>(),
        TypeId::of::<crate::replay_selection::PlaybackSelection>()
    );
    assert_eq!(
        TypeId::of::<PlaybackSelection>(),
        TypeId::of::<event_filters::replay::PlaybackSelection>()
    );
    assert_eq!(
        TypeId::of::<SensorTimeRange>(),
        TypeId::of::<crate::replay_selection::SensorTimeRange>()
    );
    assert_eq!(
        TypeId::of::<SensorTimeRange>(),
        TypeId::of::<event_filters::replay::SensorTimeRange>()
    );
    assert_eq!(
        TypeId::of::<SensorTimeBounds>(),
        TypeId::of::<event_filters::replay::SensorTimeBounds>()
    );
    assert_eq!(MAX_FILTER_COUNT, event_filters::MAX_FILTER_COUNT);
    assert_eq!(MAX_NEIGHBOR_RADIUS, event_filters::MAX_NEIGHBOR_RADIUS);
    assert_eq!(
        super::model::MAX_STATE_SENSOR_PIXELS,
        event_filters::MAX_STATE_SENSOR_PIXELS
    );
    assert_eq!(
        super::model::MAX_FILTER_STATE_BYTES,
        event_filters::MAX_FILTER_STATE_BYTES
    );
    assert_eq!(
        SENSOR_TIME_END_EXCLUSIVE_MAX,
        event_filters::replay::SENSOR_TIME_END_EXCLUSIVE_MAX
    );
    assert_eq!(
        DEFAULT_PLAYBACK_RATE,
        event_filters::replay::DEFAULT_PLAYBACK_RATE
    );
}

#[test]
fn playback_selection_validates_against_timeline_bounds() {
    let bounds = SensorTimeBounds::new(100, 300).expect("replay analysis test fixture");
    assert_eq!(PlaybackSelection::Empty.validate(bounds), Ok(()));
    assert_eq!(
        PlaybackSelection::InPoint { in_point_us: 99 }.validate(bounds),
        Err(PlaybackSelectionError::SelectionOutsideBounds)
    );
    assert_eq!(
        PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: 301
        }
        .validate(bounds),
        Ok(())
    );
    let mut draft = snapshot();
    draft.timeline.playback = PlaybackSelection::InPoint { in_point_us: 150 };
    assert_eq!(draft.timeline.selection(), Ok(None));
    draft.validate().expect("valid draft timeline");
    draft.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(150, 250).expect("replay analysis test fixture"),
    );
    assert_eq!(
        draft.timeline.selection(),
        Ok(Some(
            SensorTimeRange::new(150, 250).expect("replay analysis test fixture")
        ))
    );
}

fn controller() -> ReplayAnalysisController {
    let mut controller = ReplayAnalysisController::default();
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: false,
        replay_session_active: true,
        source_generation: Some(1),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert!(
        controller
            .accept_timeline(ReplaySessionGeneration(3), snapshot())
            .expect("replay analysis test fixture")
    );
    controller
}

fn playing_controller(rate: f64) -> ReplayAnalysisController {
    let mut controller = controller();
    let mut playing = snapshot();
    playing.timeline.playing = true;
    playing.timeline.rate = rate;
    controller
        .accept_timeline(ReplaySessionGeneration(3), playing)
        .expect("replay analysis test fixture");
    controller
}

fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
    for key in keys.split_whitespace() {
        let keystroke = gpui::Keystroke::parse(key).expect("replay analysis test fixture");
        window_cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
        window_cx.update(|window, app| window.draw(app).clear(app));
    }
}

fn clip_receipt(request: &ReplayAnalysisRequest, applied_filters_json: &str) -> ClipExportReceipt {
    let (range, mode, output_path) = match &request.operation {
        ReplayOperation::ExportClip {
            range,
            mode,
            output_path,
            ..
        } => Some((range, mode, output_path)),
        _ => None,
    }
    .expect("expected a typed clip-export request");
    ClipExportReceipt {
        input_identity: ClipInputIdentity {
            path: request.input_path.clone(),
            device: 1,
            inode: 2,
            size_bytes: 4096,
            modified_ns: 3,
            capture_id: Some("fixture-capture".into()),
        },
        output_path: output_path.clone(),
        start_sensor_time_us: range.start_us,
        end_sensor_time_us_exclusive: range.end_us_exclusive,
        clip_type: *mode,
        events_written: 24,
        triggers_written: 2,
        decoded_sensor_bytes: 384,
        output_payload_bytes: 128,
        output_file_bytes: 256,
        applied_filters_json: applied_filters_json.into(),
    }
}

fn first_request(requests: &[ReplayAnalysisRequest]) -> &ReplayAnalysisRequest {
    requests.first().expect("replay request")
}

fn dispatched_request(controller: &mut ReplayAnalysisController) -> ReplayAnalysisRequest {
    let requests = controller.take_requests();
    assert_eq!(requests.len(), 1);
    let request = requests
        .into_iter()
        .next()
        .expect("dispatched replay request");
    assert!(controller.mark_dispatched(request.generation, request.request_id));
    request
}

fn applied(
    controller: &mut ReplayAnalysisController,
    request: &ReplayAnalysisRequest,
    snapshot: ReplayAnalysisSnapshot,
) -> bool {
    controller.receive_result(ReplayAnalysisResult {
        generation: request.generation,
        request_id: request.request_id,
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot,
            temporal_state_reset: request.operation.requires_temporal_reset(),
        },
    })
}

fn temporal_chain() -> ReplayFilterChain {
    ReplayFilterChain {
        filters: vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
            start_us: 120,
            end_us_exclusive: 300,
        })],
    }
}

fn temporal_counts() -> ReplayFilterCounts {
    ReplayFilterCounts {
        input_count: 10_000,
        retained_count: 6_000,
        rejected_count: 4_000,
        stages: vec![ReplayFilterStageCounts {
            filter: ReplayFilterKind::TemporalRange,
            input_count: 10_000,
            retained_count: 6_000,
            rejected_count: 4_000,
        }],
    }
}

fn temporary_mcap(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("pcap-n51-36-7-{}-{name}.mcap", std::process::id()));
    std::fs::write(&path, b"fixture").expect("replay analysis test fixture");
    path
}

fn remove_fixture_file(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path) {
        eprintln!(
            "replay fixture cleanup failed for {}: {error}",
            path.display()
        );
    }
}

fn remove_fixture_dir(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_dir_all(path) {
        eprintln!(
            "replay fixture cleanup failed for {}: {error}",
            path.display()
        );
    }
}

fn controller_with_applied_temporal_chain() -> ReplayAnalysisController {
    let mut controller = controller();
    let chain = temporal_chain();
    controller
        .replace_draft_filters(chain.clone())
        .expect("replay analysis test fixture");
    assert!(controller.filters_dirty());
    controller
        .request_apply_filters()
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    let mut applied_snapshot = snapshot();
    applied_snapshot.filters = chain;
    applied_snapshot.filter_counts = Some(temporal_counts());
    applied_snapshot
        .validate()
        .expect("replay analysis test fixture");
    assert!(applied(&mut controller, &request, applied_snapshot));
    controller
}

#[test]
fn source_relocation_updates_the_active_replay_path() {
    let mut controller = controller();
    let relocated_path = PathBuf::from("/recordings/renamed.mcap");
    let request_id = controller
        .request_source_relocation(relocated_path.clone())
        .expect("replay analysis test fixture")
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, request_id);
    assert_eq!(request.input_path, relocated_path);
    assert!(matches!(
        &request.operation,
        ReplayOperation::RelocateSource { .. }
    ));
    let mut relocated = snapshot();
    relocated.timeline.source_path = relocated_path.clone();
    assert!(applied(&mut controller, &request, relocated));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .source_path,
        relocated_path
    );
}

#[test]
fn source_relocation_waits_for_the_inflight_replay_request() {
    let mut controller = controller();
    controller
        .request_playback(true)
        .expect("replay analysis test fixture");
    let relocated_path = PathBuf::from("/recordings/renamed.mcap");
    assert!(
        controller
            .request_source_relocation(relocated_path.clone())
            .expect("replay analysis test fixture")
            .is_none()
    );
    let playback = dispatched_request(&mut controller);
    let mut playing = snapshot();
    playing.timeline.playing = true;
    assert!(applied(&mut controller, &playback, playing));
    let relocation = dispatched_request(&mut controller);
    assert!(matches!(
        &relocation.operation,
        ReplayOperation::RelocateSource { .. }
    ));
    assert_eq!(relocation.input_path, relocated_path);
}

#[test]
fn half_open_sensor_time_supports_the_uint64_exclusive_end() {
    let range = SensorTimeRange::new(u64::MAX - 1, SENSOR_TIME_END_EXCLUSIVE_MAX)
        .expect("replay analysis test fixture");
    assert!(range.contains(u64::MAX - 1));
    assert!(range.contains(u64::MAX));
    assert!(!range.contains_boundary(u128::from(u64::MAX) - 2));
    assert!(range.contains_boundary(SENSOR_TIME_END_EXCLUSIVE_MAX));
    assert_eq!(range.last_sensor_time_us(), u64::MAX);
}

#[test]
fn range_drag_selects_moves_and_resizes_inside_the_bounds() {
    let bounds = SensorTimeBounds::new(100, 1_000).expect("replay analysis test fixture");
    let mut select =
        RangeDrag::new(RangeDragMode::New, 800, None).expect("replay analysis test fixture");
    select.selection.update(200);
    assert_eq!(
        select.range(bounds),
        Some(SensorTimeRange::new(200, 801).expect("replay analysis test fixture"))
    );
    let original = SensorTimeRange::new(200, 601).expect("replay analysis test fixture");
    let mut moved = RangeDrag::new(RangeDragMode::Move, 400, Some(original))
        .expect("replay analysis test fixture");
    moved.selection.update(500);
    assert_eq!(
        moved.range(bounds),
        Some(SensorTimeRange::new(300, 701).expect("replay analysis test fixture"))
    );
    let mut resized_in = RangeDrag::new(RangeDragMode::MoveIn, 0, Some(original))
        .expect("replay analysis test fixture");
    resized_in.selection.update(900);
    assert_eq!(
        resized_in.range(bounds),
        Some(SensorTimeRange::new(600, 601).expect("replay analysis test fixture"))
    );
    let mut resized_out = RangeDrag::new(RangeDragMode::MoveOut, 0, Some(original))
        .expect("replay analysis test fixture");
    resized_out.selection.update(100);
    assert_eq!(
        resized_out.range(bounds),
        Some(SensorTimeRange::new(200, 201).expect("replay analysis test fixture"))
    );
    let click =
        RangeDrag::new(RangeDragMode::New, 300, None).expect("replay analysis test fixture");
    assert_eq!(click.range(bounds), None);
}

#[test]
fn playing_preview_updates_the_display_without_rewriting_acknowledged_state() {
    let mut controller = controller();
    let mut playing = snapshot();
    playing.timeline.playing = true;
    controller
        .accept_timeline(ReplaySessionGeneration(3), playing)
        .expect("replay analysis test fixture");
    assert!(controller.preview_frame_painted(1, 235));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .cursor_us,
        200
    );
    assert!(!controller.preview_frame_painted(1, 245));
    assert!(!controller.preview_frame_painted(2, 301));
}

#[test]
fn playback_cursor_advances_with_elapsed_wall_clock_at_each_rate() {
    let anchor = Instant::now();
    let mut normal = playing_controller(1.0);
    normal.reset_playback_cursor_at(anchor);
    assert_eq!(normal.displayed_cursor_us_at(anchor), Some(200));
    assert_eq!(
        normal.displayed_cursor_us_at(anchor + Duration::from_micros(25)),
        Some(225)
    );
    assert!(normal.cursor_animation_active_at(anchor + Duration::from_micros(25)));

    let mut half = playing_controller(0.5);
    half.reset_playback_cursor_at(anchor);
    assert_eq!(
        half.displayed_cursor_us_at(anchor + Duration::from_micros(40)),
        Some(220)
    );

    assert_eq!(
        normal.displayed_cursor_us_at(anchor + Duration::from_micros(99)),
        Some(299)
    );
    assert_eq!(
        normal.displayed_cursor_us_at(anchor + Duration::from_micros(100)),
        Some(300)
    );
    assert_eq!(
        normal.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
        Some(300)
    );
    assert!(!normal.cursor_animation_active_at(anchor + Duration::from_micros(100)));
}

#[test]
fn pause_freezes_the_cursor_at_the_acknowledged_position() {
    let mut controller = playing_controller(1.0);
    let anchor = Instant::now();
    controller.reset_playback_cursor_at(anchor);
    let pause = controller
        .request_playback(false)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, pause);
    let mut paused = snapshot();
    paused.timeline.cursor_us = 225;
    paused.timeline.previous_step_target_us = Some(200);
    paused.timeline.next_step_target_us = Some(250);
    assert!(applied(&mut controller, &request, paused));
    assert_eq!(
        controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
        Some(225)
    );
    assert!(!controller.cursor_animation_active_at(anchor + Duration::from_secs(1)));
}

#[test]
fn playback_rate_change_reanchors_the_wall_clock() {
    let mut controller = playing_controller(1.0);
    let anchor = Instant::now();
    controller.reset_playback_cursor_at(anchor);
    let rate = controller
        .request_rate(0.5)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, rate);
    let mut changed = snapshot();
    changed.timeline.playing = true;
    changed.timeline.rate = 0.5;
    changed.timeline.cursor_us = 240;
    changed.timeline.previous_step_target_us = Some(220);
    changed.timeline.next_step_target_us = Some(260);
    assert!(applied(&mut controller, &request, changed));
    let reanchored = controller
        .playback_cursor_clock
        .expect("replay analysis test fixture");
    assert_eq!(reanchored.anchor_sensor_time_us, 240);
    assert_eq!(reanchored.rate, 0.5);
    assert!(reanchored.anchored_at >= anchor);
    assert_eq!(
        controller.displayed_cursor_us_at(reanchored.anchored_at + Duration::from_micros(40)),
        Some(260)
    );
}

#[test]
fn frame_paint_does_not_reanchor_playback_but_explicit_seek_settles_once() {
    let mut controller = playing_controller(1.0);
    let anchor = Instant::now();
    controller.reset_playback_cursor_at(anchor);
    assert!(controller.preview_frame_painted(1, 260));
    let painted = controller
        .playback_cursor_clock
        .expect("replay analysis test fixture");
    assert_eq!(painted.anchor_sensor_time_us, 200);
    assert_eq!(
        controller.displayed_cursor_us_at(painted.anchored_at + Duration::from_micros(20)),
        Some(220)
    );

    controller
        .request_seek(150)
        .expect("replay analysis test fixture");
    assert_eq!(controller.seek_settle_target_us, Some(150));
    assert!(!controller.preview_frame_painted(2, 280));
    assert_eq!(
        controller
            .playback_cursor_clock
            .expect("replay analysis test fixture")
            .anchor_sensor_time_us,
        200
    );

    let seek = dispatched_request(&mut controller);
    let mut sought = snapshot();
    sought.timeline.playing = true;
    sought.timeline.cursor_us = 150;
    sought.timeline.previous_step_target_us = Some(120);
    sought.timeline.next_step_target_us = Some(180);
    assert!(applied(&mut controller, &seek, sought));
    assert_eq!(controller.seek_settle_target_us, Some(150));
    assert!(!controller.preview_frame_painted(3, 280));
    assert!(controller.preview_frame_painted(4, 150));
    assert_eq!(controller.seek_settle_target_us, None);
    assert_eq!(
        controller
            .playback_cursor_clock
            .expect("replay analysis test fixture")
            .anchor_sensor_time_us,
        150
    );
}

#[test]
fn scrub_target_wins_over_the_wall_clock_and_frame_anchoring() {
    let mut controller = playing_controller(1.0);
    let anchor = Instant::now();
    controller.reset_playback_cursor_at(anchor);
    controller
        .begin_scrub()
        .expect("replay analysis test fixture");
    controller
        .update_scrub(150)
        .expect("replay analysis test fixture");
    assert_eq!(
        controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
        Some(150)
    );
    assert!(!controller.cursor_animation_active_at(anchor + Duration::from_secs(1)));
    assert!(!controller.preview_frame_painted(1, 280));
    assert_eq!(
        controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
        Some(150)
    );
}

#[gpui::test]
async fn play_again_at_end_requests_playback_instead_of_pause(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        let mut controller = playing_controller(1.0);
        let timeline = &mut controller
            .connected
            .as_mut()
            .expect("replay analysis test fixture")
            .1
            .timeline;
        timeline.cursor_us = timeline.sensor_time_range.end_us_inclusive;
        panel.controller = controller;
        cx.notify();
    });
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::TogglePlayback, cx);
    });
    panel.update(window_cx, |panel, _| {
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(
            &first_request(&requests).operation,
            ReplayOperation::SetPlayback { playing: true }
        ));
    });
}

#[gpui::test]
async fn mounted_playback_cursor_requests_frames_only_while_animating(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        let mut controller = playing_controller(1.0);
        controller
            .connected
            .as_mut()
            .expect("replay analysis test fixture")
            .1
            .timeline
            .sensor_time_range =
            SensorTimeBounds::new(100, 1_000_000_000).expect("replay analysis test fixture");
        controller.reset_playback_cursor_at(Instant::now());
        panel.controller = controller;
        cx.notify();
    });
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        window_cx.update(|window, app| window.simulate_next_frame(app)),
        1
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        window_cx.update(|window, app| window.simulate_next_frame(app)),
        1
    );

    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::TogglePlayback, cx);
    });
    let pause_request = panel.update(window_cx, |panel, cx| {
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        cx.notify();
        requests.into_iter().next().expect("replay pause request")
    });
    panel.update(window_cx, |panel, cx| {
        assert!(
            panel
                .controller
                .mark_dispatched(pause_request.generation, pause_request.request_id)
        );
        let mut paused = snapshot();
        paused.timeline.playing = false;
        assert!(panel.receive_result(
            ReplayAnalysisResult {
                generation: pause_request.generation,
                request_id: pause_request.request_id,
                outcome: ReplayAnalysisOutcome::Applied {
                    snapshot: paused,
                    temporal_state_reset: false,
                },
            },
            cx,
        ));
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.update(|window, app| window.simulate_next_frame(app));
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        window_cx.update(|window, app| window.simulate_next_frame(app)),
        0
    );

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(ReplayHostContext::default(), cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        window_cx.update(|window, app| window.simulate_next_frame(app)),
        0
    );
}

#[test]
fn sparse_scrub_acknowledgement_releases_the_latest_target_without_an_exact_event() {
    let mut controller = controller();
    controller
        .begin_scrub()
        .expect("replay analysis test fixture");
    controller
        .update_scrub(141)
        .expect("replay analysis test fixture");
    let first = dispatched_request(&mut controller);
    controller
        .update_scrub(261)
        .expect("replay analysis test fixture");
    let mut first_snapshot = snapshot();
    first_snapshot.timeline.cursor_us = 141;
    first_snapshot.timeline.previous_step_target_us = Some(120);
    first_snapshot.timeline.next_step_target_us = Some(160);
    assert!(applied(&mut controller, &first, first_snapshot));
    let next = dispatched_request(&mut controller);
    assert_eq!(
        next.operation,
        ReplayOperation::Seek {
            sensor_time_us: 261,
            reset_temporal_state: true,
        }
    );
    controller
        .release_scrub()
        .expect("replay analysis test fixture");
    assert!(!controller.preview_frame_painted(1, 140));
    let mut final_snapshot = snapshot();
    final_snapshot.timeline.cursor_us = 261;
    final_snapshot.timeline.previous_step_target_us = Some(240);
    final_snapshot.timeline.next_step_target_us = Some(280);
    assert!(applied(&mut controller, &next, final_snapshot));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .cursor_us,
        261
    );
    assert!(controller.pending_request().is_none());
    assert_eq!(controller.scrub_target_us(), None);
    assert!(controller.last_scrub_paint_latency().is_none());
}

#[test]
fn relative_replay_time_keeps_millisecond_digits_stable_across_unit_boundaries() {
    assert_eq!(format_relative_time(0), "00:00.000");
    assert_eq!(format_relative_time(59_999_999), "00:59.999");
    assert_eq!(format_relative_time(60_000_000), "01:00.000");
    assert_eq!(format_relative_time(3_600_000_000), "01:00:00.000");
}

#[test]
fn selectable_time_units_preserve_microseconds_without_floating_point_rounding() {
    for (unit, expected) in [
        (ReplayTimeUnit::Clock, "00:01.234"),
        (ReplayTimeUnit::Seconds, "1.234567 s"),
        (ReplayTimeUnit::Milliseconds, "1234.567 ms"),
        (ReplayTimeUnit::Microseconds, "1234567 µs"),
    ] {
        assert_eq!(unit.format(1_234_567), expected);
    }
    assert_eq!(ReplayTimeUnit::Seconds.format(0), "0.000000 s");
    assert_eq!(ReplayTimeUnit::Milliseconds.format(999), "0.999 ms");
    assert_eq!(
        ReplayTimeUnit::Microseconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
        "18446744073709551616 µs"
    );
    assert_eq!(
        ReplayTimeUnit::Seconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
        "18446744073709.551616 s"
    );
}

#[gpui::test]
async fn mounted_time_unit_choices_work_with_pointer_and_keyboard_without_seeking(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let track = window_cx
        .debug_bounds("replay-timeline-track")
        .expect("replay analysis test fixture");
    for unit in ReplayTimeUnit::ALL {
        panel.update(window_cx, |panel, cx| {
            if !panel.overlay_is(PanelOverlay::TimeUnitMenu) {
                panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
            }
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let bounds = window_cx
            .debug_bounds(unit.element_id())
            .expect("replay analysis test fixture");
        assert!(bounds.bottom() <= px(768.));
        window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.time_unit, unit);
            assert!(!panel.overlay_is(PanelOverlay::TimeUnitMenu));
            assert_eq!(
                panel
                    .controller
                    .snapshot()
                    .expect("replay analysis test fixture")
                    .timeline
                    .sensor_time_range,
                snapshot().timeline.sensor_time_range
            );
            assert_eq!(
                panel
                    .controller
                    .snapshot()
                    .expect("replay analysis test fixture")
                    .timeline
                    .cursor_us,
                200
            );
            assert!(panel.controller.pending_request().is_none());
        });
        assert_eq!(window_cx.debug_bounds("replay-timeline-track"), Some(track));
    }
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    let focus = panel.read_with(window_cx, |panel, _| {
        panel
            .time_unit_focus
            .get(1)
            .expect("time unit focus")
            .clone()
    });
    window_cx.update(|window, app| focus.focus(window, app));
    press_and_release_keys(window_cx, "enter");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.time_unit, ReplayTimeUnit::Seconds)
    });
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    let focus = panel.read_with(window_cx, |panel, _| {
        panel
            .time_unit_focus
            .get(2)
            .expect("time unit focus")
            .clone()
    });
    window_cx.update(|window, app| focus.focus(window, app));
    press_and_release_keys(window_cx, "space");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.time_unit, ReplayTimeUnit::Milliseconds)
    });
}

#[gpui::test]
async fn mounted_controls_stay_in_place_across_pending_playback_and_error_states(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    for width in [640., 756., 1024., 1440.] {
        window_cx.simulate_resize(gpui::size(px(width), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.message = None;
            panel.secondary_tools = Disclosure::Expanded;
            panel.filter_drawer = FilterDrawerState::Open;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let ids = [
            "replay-step-back",
            "replay-play-pause",
            "replay-step-forward",
            "replay-timeline-track",
            "replay-filter-apply",
            "replay-filter-reset",
            "replay-filter-bypass",
        ];
        let baseline = ids.map(|id| {
            window_cx
                .debug_bounds(id)
                .expect("replay analysis test fixture")
        });
        for state in 0..4 {
            panel.update(window_cx, |panel, cx| match state {
                0 => panel.activate(PanelAction::TogglePlayback, cx),
                1 => {
                    let request = dispatched_request(&mut panel.controller);
                    let mut playing = snapshot();
                    playing.timeline.playing = true;
                    panel.receive_result(
                        ReplayAnalysisResult {
                            generation: request.generation,
                            request_id: request.request_id,
                            outcome: ReplayAnalysisOutcome::Applied {
                                snapshot: playing,
                                temporal_state_reset: false,
                            },
                        },
                        cx,
                    );
                }
                2 => panel.activate(
                    PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                    cx,
                ),
                _ => {
                    panel.message = Some(
                        "The replay request could not be applied. Try the action again.".repeat(8),
                    );
                    cx.notify();
                }
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            for (id, expected) in ids.into_iter().zip(baseline) {
                assert_eq!(
                    window_cx.debug_bounds(id),
                    Some(expected),
                    "{id} moved at width {width}, state {state}"
                );
            }
        }
        panel.update(window_cx, |panel, cx| {
            let timeline = &mut panel
                .controller
                .connected
                .as_mut()
                .expect("replay analysis test fixture")
                .1
                .timeline;
            timeline.cursor_us = timeline.sensor_time_range.end_us_inclusive;
            timeline.previous_step_target_us = Some(timeline.cursor_us - 1);
            timeline.next_step_target_us = None;
            panel.message = None;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert_eq!(
            window_cx.debug_bounds("replay-play-pause"),
            baseline.get(1).copied(),
            "Play Again keeps the primary control width at width {width}"
        );
        assert!(window_cx.debug_bounds("replay-current-time").is_some());
        assert!(window_cx.debug_bounds("replay-duration").is_some());
    }
}

#[test]
fn nonzero_recording_origin_uses_the_same_duration_for_labels_targets_and_selection() {
    let bounds =
        SensorTimeBounds::new(1_708_000, 66_451_259).expect("replay analysis test fixture");
    assert_eq!(bounds.span_us(), 64_743_259);
    assert_eq!(format_relative_time(bounds.span_us()), "01:04.743");
    for (fraction, sensor_time_us) in [
        (0.0, 1_708_000),
        (0.25, 17_893_815),
        (0.5, 34_079_630),
        (0.75, 50_265_444),
        (1.0, 66_451_259),
    ] {
        assert_eq!(
            bounds
                .sensor_time_at_fraction(fraction)
                .expect("replay analysis test fixture"),
            sensor_time_us
        );
        assert!(
            (bounds.fraction_at(u128::from(sensor_time_us)) - f64::from(fraction)).abs()
                <= 1.0 / bounds.span_us() as f64
        );
    }
    assert_eq!(bounds.elapsed_us(bounds.start_us), 0);
    assert_eq!(bounds.elapsed_us(bounds.end_us_inclusive), bounds.span_us());
    let selection = bounds.as_exclusive_range();
    assert_eq!(selection.start_us, 1_708_000);
    assert_eq!(selection.end_us_exclusive, 66_451_260);
    assert!(selection.contains(bounds.end_us_inclusive));
    assert_eq!(bounds.fraction_at(selection.end_us_exclusive), 1.0);
    assert_eq!(
        bounds.sensor_time_at_fraction(f32::NAN),
        Err(PlaybackSelectionError::NonFiniteFraction)
    );
}

#[test]
fn filter_contract_validates_half_open_ranges_geometry_order_and_bounds() {
    let bounds = SensorTimeRange::new(100, 301).expect("replay analysis test fixture");
    let geometry = SensorGeometry::new(1280, 720).expect("replay analysis test fixture");
    let mut chain = ReplayFilterChain {
        filters: vec![
            ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: 120,
                end_us_exclusive: 300,
            }),
            ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                x_min: 1,
                y_min: 1,
                x_max_exclusive: 1280,
                y_max_exclusive: 720,
            }),
            ReplayFilterSpec::Polarity(PolarityFilter {
                include_on: true,
                include_off: false,
            }),
            ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us: 25 }),
            ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                time_window_us: 30,
                radius_px: 4,
                min_neighbors: 80,
            }),
        ],
    };
    chain
        .validate(bounds, geometry)
        .expect("valid filter chain");
    assert!(chain.kind_order().len() == MAX_FILTER_COUNT);
    let temporal = match chain.filters.first_mut() {
        Some(ReplayFilterSpec::TemporalRange(temporal)) => temporal,
        _ => std::panic::resume_unwind(Box::new("temporal filter order changed")),
    };
    temporal.end_us_exclusive = 302;
    assert_eq!(
        chain.validate(bounds, geometry),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::TemporalRangeOutsideReplay
        })
    );
    let temporal = match chain.filters.first_mut() {
        Some(ReplayFilterSpec::TemporalRange(temporal)) => temporal,
        _ => std::panic::resume_unwind(Box::new("temporal filter order changed")),
    };
    temporal.end_us_exclusive = 300;
    let roi = match chain.filters.get_mut(1) {
        Some(ReplayFilterSpec::SpatialRoi(roi)) => roi,
        _ => std::panic::resume_unwind(Box::new("ROI filter order changed")),
    };
    roi.x_max_exclusive = 1281;
    assert_eq!(
        chain.validate(bounds, geometry),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::SpatialRoiOutsideGeometry
        })
    );
    let roi = match chain.filters.get_mut(1) {
        Some(ReplayFilterSpec::SpatialRoi(roi)) => roi,
        _ => std::panic::resume_unwind(Box::new("ROI filter order changed")),
    };
    roi.x_max_exclusive = 1280;
    let polarity = chain.filters.get(2).expect("polarity filter").clone();
    chain.filters.push(polarity);
    assert_eq!(
        chain.validate(bounds, geometry),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::FilterCountExceeded
        })
    );
    assert_eq!(
        ReplayFilterChain {
            filters: vec![
                ReplayFilterSpec::Polarity(PolarityFilter {
                    include_on: true,
                    include_off: false,
                }),
                ReplayFilterSpec::Polarity(PolarityFilter {
                    include_on: false,
                    include_off: true,
                }),
            ],
        }
        .validate(bounds, geometry),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::DuplicateFilterKind(FilterKind::Polarity)
        })
    );
    assert_eq!(
        ReplayFilterChain {
            filters: vec![ReplayFilterSpec::SpatiotemporalNeighbor(
                SpatiotemporalNeighborFilter {
                    time_window_us: 1,
                    radius_px: MAX_NEIGHBOR_RADIUS + 1,
                    min_neighbors: 1,
                }
            )],
        }
        .validate(bounds, geometry),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::InvalidNeighborRadius
        })
    );
    assert_eq!(
        ReplayFilterChain {
            filters: vec![ReplayFilterSpec::PerPixelRefractory(
                PerPixelRefractoryFilter { refractory_us: 1 }
            )],
        }
        .validate(
            bounds,
            SensorGeometry::new(2049, 1024).expect("replay analysis test fixture")
        ),
        Err(ReplayControllerError::InvalidFilter {
            source: FilterError::SensorStateLimitExceeded
        })
    );
}

#[test]
fn combined_temporal_filters_respect_the_actual_state_budget() {
    let bounds = SensorTimeRange::new(100, 301).expect("replay analysis test fixture");
    let refractory =
        ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us: 25 });
    let neighbor = ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
        time_window_us: 30,
        radius_px: 1,
        min_neighbors: 1,
    });
    let large = SensorGeometry::new(2048, 1024).expect("replay analysis test fixture");
    for filter in [&refractory, &neighbor] {
        ReplayFilterChain {
            filters: vec![filter.clone()],
        }
        .validate(bounds, large)
        .expect("replay analysis test fixture");
    }
    let combined = ReplayFilterChain {
        filters: vec![refractory, neighbor],
    };
    for height in [911, 1024] {
        let error = combined
            .validate(
                bounds,
                SensorGeometry::new(2048, height).expect("replay analysis test fixture"),
            )
            .expect_err("filter state budget must be enforced");
        assert_eq!(
            error,
            ReplayControllerError::InvalidFilter {
                source: FilterError::FilterStateByteBudgetExceeded
            }
        );
        assert!(error.to_string().contains("published budget"));
    }
    combined
        .validate(
            bounds,
            SensorGeometry::new(2048, 910).expect("replay analysis test fixture"),
        )
        .expect("replay analysis test fixture");
}

#[test]
fn drag_seeks_each_latest_target_after_the_matching_preview_paint() {
    let mut controller = controller();
    controller
        .begin_scrub()
        .expect("replay analysis test fixture");
    controller
        .update_scrub(140)
        .expect("replay analysis test fixture");
    let first = dispatched_request(&mut controller);
    assert_eq!(
        first.operation,
        ReplayOperation::Seek {
            sensor_time_us: 140,
            reset_temporal_state: true,
        }
    );
    controller
        .update_scrub(188)
        .expect("replay analysis test fixture");
    controller
        .update_scrub(260)
        .expect("replay analysis test fixture");
    assert_eq!(controller.scrub_target_us(), Some(260));
    assert!(controller.take_requests().is_empty());
    assert_eq!(
        controller
            .release_scrub()
            .expect("replay analysis test fixture"),
        Some(first.request_id)
    );

    let mut first_snapshot = snapshot();
    first_snapshot.timeline.cursor_us = 140;
    first_snapshot.timeline.previous_step_target_us = Some(120);
    first_snapshot.timeline.next_step_target_us = Some(160);
    first_snapshot.validate().expect("valid scrub snapshot");
    assert!(applied(&mut controller, &first, first_snapshot));
    assert!(controller.preview_frame_painted(1, 140));
    assert!(controller.last_scrub_paint_latency().is_some());
    let second = dispatched_request(&mut controller);
    assert_eq!(
        second.operation,
        ReplayOperation::Seek {
            sensor_time_us: 260,
            reset_temporal_state: true,
        }
    );

    let mut final_snapshot = snapshot();
    final_snapshot.timeline.cursor_us = 260;
    final_snapshot.timeline.previous_step_target_us = Some(240);
    final_snapshot.timeline.next_step_target_us = Some(280);
    final_snapshot.validate().expect("valid scrub snapshot");
    assert!(applied(&mut controller, &second, final_snapshot));
    assert!(controller.preview_frame_painted(2, 260));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .cursor_us,
        260
    );
    assert_eq!(controller.scrub_target_us(), None);
    assert!(controller.pending_request().is_none());
}

#[test]
fn drag_matches_painted_frames_in_both_result_orders_without_accepting_old_frames() {
    for paint_before_result in [false, true] {
        let mut controller = controller();
        assert!(!controller.preview_frame_painted(10, 200));
        controller
            .begin_scrub()
            .expect("replay analysis test fixture");
        controller
            .update_scrub(140)
            .expect("replay analysis test fixture");
        let first = dispatched_request(&mut controller);
        controller
            .update_scrub(260)
            .expect("replay analysis test fixture");
        assert!(!controller.preview_frame_painted(11, 200));
        if paint_before_result {
            assert!(!controller.preview_frame_painted(12, 140));
        }
        let mut first_snapshot = snapshot();
        first_snapshot.timeline.cursor_us = 140;
        first_snapshot.timeline.previous_step_target_us = Some(120);
        first_snapshot.timeline.next_step_target_us = Some(160);
        first_snapshot.validate().expect("valid scrub snapshot");
        assert!(controller.receive_result_with_preview(
            ReplayAnalysisResult {
                generation: first.generation,
                request_id: first.request_id,
                outcome: ReplayAnalysisOutcome::Applied {
                    snapshot: first_snapshot,
                    temporal_state_reset: true,
                },
            },
            Some(12),
        ));
        if !paint_before_result {
            assert!(matches!(
                controller
                    .pending_request()
                    .map(|request| &request.operation),
                Some(ReplayOperation::Seek {
                    sensor_time_us: 260,
                    ..
                })
            ));
            assert!(!controller.preview_frame_painted(11, 200));
            assert!(controller.preview_frame_painted(12, 140));
        }
        assert_eq!(controller.scrub_target_us(), Some(260));
        assert!(controller.last_scrub_paint_latency().is_some());
        assert!(!controller.preview_frame_painted(12, 140));
        let next = dispatched_request(&mut controller);
        assert_eq!(
            next.operation,
            ReplayOperation::Seek {
                sensor_time_us: 260,
                reset_temporal_state: true,
            }
        );
        assert!(matches!(controller.scrub, ScrubState::Dragging(_)));
    }
}

#[test]
fn cancelling_a_playing_drag_restores_position_and_playback_after_paint() {
    let mut controller = controller();
    controller
        .connected
        .as_mut()
        .expect("replay analysis test fixture")
        .1
        .timeline
        .playing = true;
    controller
        .begin_scrub()
        .expect("replay analysis test fixture");
    controller
        .update_scrub(260)
        .expect("replay analysis test fixture");
    let pause = dispatched_request(&mut controller);
    assert_eq!(
        pause.operation,
        ReplayOperation::SetPlayback { playing: false }
    );
    let mut paused_snapshot = snapshot();
    paused_snapshot.timeline.playing = false;
    assert!(applied(&mut controller, &pause, paused_snapshot));

    let queued_seek = controller
        .pending_request()
        .expect("replay analysis test fixture")
        .clone();
    assert_eq!(
        queued_seek.operation,
        ReplayOperation::Seek {
            sensor_time_us: 260,
            reset_temporal_state: true,
        }
    );
    assert_eq!(
        controller
            .cancel_scrub()
            .expect("replay analysis test fixture"),
        Some(queued_seek.request_id)
    );
    let seek = dispatched_request(&mut controller);
    assert_eq!(
        seek.operation,
        ReplayOperation::Seek {
            sensor_time_us: 200,
            reset_temporal_state: true,
        }
    );
    let mut restored_snapshot = snapshot();
    restored_snapshot.timeline.playing = false;
    assert!(applied(&mut controller, &seek, restored_snapshot));
    assert!(controller.preview_frame_painted(1, 200));

    let resume = dispatched_request(&mut controller);
    assert_eq!(
        resume.operation,
        ReplayOperation::SetPlayback { playing: true }
    );
    let mut resumed_snapshot = snapshot();
    resumed_snapshot.timeline.playing = true;
    assert!(applied(&mut controller, &resume, resumed_snapshot));
    assert_eq!(controller.scrub_target_us(), None);
    assert!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .playing
    );
}

#[test]
fn invalid_scrub_range_does_not_replace_the_last_valid_drag_position() {
    let mut controller = controller();
    controller
        .begin_scrub()
        .expect("replay analysis test fixture");
    controller
        .update_scrub(150)
        .expect("replay analysis test fixture");
    assert_eq!(
        controller.update_scrub(301),
        Err(ReplayControllerError::InvalidRange(
            ReplayRangeError::PlayPositionOutsideRecording
        ))
    );
    let request_id = controller
        .release_scrub()
        .expect("replay analysis test fixture")
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, request_id);
    assert_eq!(
        request.operation,
        ReplayOperation::Seek {
            sensor_time_us: 150,
            reset_temporal_state: true,
        }
    );
}

#[test]
fn backward_step_is_a_temporal_state_resetting_seek_and_ack_is_authoritative() {
    let mut controller = controller();
    let request_id = controller
        .request_step_backward()
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, request_id);
    assert_eq!(
        request.operation,
        ReplayOperation::StepBackward {
            from_sensor_time_us: 200,
            to_sensor_time_us: 180,
            reset_temporal_state: true,
        }
    );
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .cursor_us,
        200
    );
    let mut response = snapshot();
    response.timeline.cursor_us = 180;
    response.timeline.previous_step_target_us = Some(160);
    response.timeline.next_step_target_us = Some(200);
    assert!(applied(&mut controller, &request, response));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .cursor_us,
        180
    );
}

#[test]
fn playing_step_waits_for_pause_ack_and_uses_updated_cursor_and_neighbor() {
    for forward in [false, true] {
        let mut controller = controller();
        let mut playing = snapshot();
        playing.timeline.playing = true;
        controller
            .accept_timeline(ReplaySessionGeneration(3), playing)
            .expect("replay analysis test fixture");
        let pause_id = if forward {
            controller
                .request_step_forward()
                .expect("replay analysis test fixture")
        } else {
            controller
                .request_step_backward()
                .expect("replay analysis test fixture")
        };
        let pause = dispatched_request(&mut controller);
        assert_eq!(pause.request_id, pause_id);
        assert_eq!(
            pause.operation,
            ReplayOperation::SetPlayback { playing: false }
        );
        let mut paused = snapshot();
        paused.timeline.cursor_us = 240;
        paused.timeline.previous_step_target_us = Some(220);
        paused.timeline.next_step_target_us = Some(260);
        assert!(applied(&mut controller, &pause, paused));
        let step = dispatched_request(&mut controller);
        assert_eq!(
            step.operation,
            if forward {
                ReplayOperation::StepForward {
                    from_sensor_time_us: 240,
                    to_sensor_time_us: 260,
                    reset_temporal_state: true,
                }
            } else {
                ReplayOperation::StepBackward {
                    from_sensor_time_us: 240,
                    to_sensor_time_us: 220,
                    reset_temporal_state: true,
                }
            }
        );
        let mut stepped = snapshot();
        stepped.timeline.cursor_us = if forward { 260 } else { 220 };
        stepped.timeline.previous_step_target_us = Some(200);
        stepped.timeline.next_step_target_us = Some(280);
        assert!(applied(&mut controller, &step, stepped));
        assert!(
            !controller
                .snapshot()
                .expect("replay analysis test fixture")
                .timeline
                .playing
        );
        assert!(controller.pending_request().is_none());
    }
}

#[test]
fn play_and_pause_are_acknowledged_timeline_requests() {
    let mut controller = controller();
    for playing in [true, false] {
        let request_id = controller
            .request_playback(playing)
            .expect("replay analysis test fixture");
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(request.operation, ReplayOperation::SetPlayback { playing });
        let mut response = controller
            .snapshot()
            .expect("replay analysis test fixture")
            .clone();
        response.timeline.playing = playing;
        assert!(applied(&mut controller, &request, response));
        assert_eq!(
            controller
                .snapshot()
                .expect("replay analysis test fixture")
                .timeline
                .playing,
            playing
        );
    }
}

#[test]
fn playback_rate_is_typed_validated_and_acknowledged() {
    let mut controller = controller();
    let request_id = controller
        .request_rate(0.5)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, request_id);
    assert_eq!(request.operation, ReplayOperation::SetRate { rate: 0.5 });
    let mut response = controller
        .snapshot()
        .expect("replay analysis test fixture")
        .clone();
    response.timeline.rate = 0.5;
    assert!(applied(&mut controller, &request, response));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .rate,
        0.5
    );
    assert_eq!(ReplayRate::step(0.5, false), Some(ReplayRate::Quarter));
    assert_eq!(ReplayRate::step(0.5, true), Some(ReplayRate::Normal));
    assert_eq!(ReplayRate::step(0.1, false), None);
    assert_eq!(ReplayRate::step(2.0, true), None);
    for rate in [0.0, -0.1, 2.5, f64::NAN, f64::INFINITY] {
        assert!(
            matches!(
                controller.request_rate(rate),
                Err(ReplayControllerError::InvalidParameters(
                    ReplayParameterError::PlaybackRate { .. }
                ))
            ),
            "accepted invalid playback rate {rate}"
        );
    }
}

#[gpui::test]
async fn mounted_speed_buttons_are_compact_and_keyboard_steppable(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let menu = window_cx
        .debug_bounds("replay-speed-menu")
        .expect("replay analysis test fixture");
    assert!(menu.size.width <= px(72.));
    window_cx.simulate_mouse_move(menu.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(menu.center(), MouseButton::Left, gpui::Modifiers::default());
    window_cx.simulate_mouse_up(menu.center(), MouseButton::Left, gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    let mut buttons = Vec::new();
    for rate in ReplayRate::ALL {
        let bounds = window_cx
            .debug_bounds(rate.element_id())
            .expect("replay analysis test fixture");
        assert!(bounds.size.width <= px(64.));
        assert!(bounds.size.height <= px(40.));
        assert!(bounds.bottom() <= px(480.));
        buttons.push(bounds.center());
    }
    let half = window_cx
        .debug_bounds("replay-speed-0-5")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(half.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(half.center(), MouseButton::Left, gpui::Modifiers::default());
    window_cx.simulate_mouse_up(half.center(), MouseButton::Left, gpui::Modifiers::default());
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .pending_request()
                .map(|request| request.operation.clone()),
            Some(ReplayOperation::SetRate { rate: 0.5 })
        );
    });
    panel.update(window_cx, |panel, cx| {
        let request = dispatched_request(&mut panel.controller);
        let mut response = snapshot();
        response.timeline.rate = 0.5;
        assert!(panel.receive_result(
            ReplayAnalysisResult {
                generation: request.generation,
                request_id: request.request_id,
                outcome: ReplayAnalysisOutcome::Applied {
                    snapshot: response,
                    temporal_state_reset: false,
                },
            },
            cx,
        ));
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    let focus = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
    window_cx.update(|window, app| focus.focus(window, app));
    window_cx.simulate_keystrokes("<");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .pending_request()
                .map(|request| request.operation.clone()),
            Some(ReplayOperation::SetRate { rate: 0.25 })
        );
    });
    assert_eq!(buttons.len(), ReplayRate::ALL.len());
}

#[test]
fn playback_filter_draft_order_reset_and_bypass_are_typed_requests() {
    let mut controller = controller();
    controller
        .add_filter(ReplayFilterKind::TemporalRange)
        .expect("add temporal filter");
    controller
        .add_filter(ReplayFilterKind::Polarity)
        .expect("add polarity filter");
    controller
        .move_filter(1, true)
        .expect("replay analysis test fixture");
    controller
        .toggle_polarity(0, true)
        .expect("replay analysis test fixture");
    assert!(controller.filters_dirty());
    let apply_id = controller
        .request_apply_filters()
        .expect("replay analysis test fixture");
    let apply = dispatched_request(&mut controller);
    assert_eq!(apply.request_id, apply_id);
    let (filters, preserve_original_events, reset_temporal_state) = match &apply.operation {
        ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
            reset_temporal_state,
        } => Some((filters, preserve_original_events, reset_temporal_state)),
        _ => None,
    }
    .expect("filter edit was not typed as SetFilters");
    assert!(*preserve_original_events);
    assert!(*reset_temporal_state);
    assert_eq!(
        filters.kind_order(),
        vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
    );
    let mut response = snapshot();
    response.filters = filters.clone();
    assert!(applied(&mut controller, &apply, response));
    assert!(!controller.filters_dirty());
    controller.request_set_bypass(true).expect("request bypass");
    let bypass = dispatched_request(&mut controller);
    assert_eq!(
        bypass.operation,
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: true,
            reset_temporal_state: true,
        }
    );
    let mut response = controller
        .snapshot()
        .expect("replay analysis test fixture")
        .clone();
    response.filters_bypassed = true;
    assert!(applied(&mut controller, &bypass, response));
    controller
        .request_reset_filters()
        .expect("request filter reset");
    let reset = dispatched_request(&mut controller);
    assert_eq!(
        reset.operation,
        ReplayOperation::ResetFilters {
            preserve_original_events: true,
            reset_temporal_state: true,
        }
    );
    let mut response = snapshot();
    response.filters_bypassed = true;
    assert!(applied(&mut controller, &reset, response));
    assert_eq!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .timeline
            .source_path,
        PathBuf::from("/recordings/source.mcap")
    );
    assert!(
        controller
            .snapshot()
            .expect("replay analysis test fixture")
            .filters
            .filters
            .is_empty()
    );
}

#[test]
fn rejected_and_stale_generation_or_request_results_never_overwrite_state() {
    let mut controller = controller();
    let id = controller
        .request_seek(220)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    let prior = controller
        .snapshot()
        .expect("replay analysis test fixture")
        .clone();
    assert!(!controller.receive_result(ReplayAnalysisResult {
        generation: ReplaySessionGeneration(2),
        request_id: id,
        outcome: ReplayAnalysisOutcome::Rejected("old source".into()),
    }));
    assert!(!controller.receive_result(ReplayAnalysisResult {
        generation: request.generation,
        request_id: ReplayRequestId(id.0 + 1),
        outcome: ReplayAnalysisOutcome::Rejected("wrong request".into()),
    }));
    assert_eq!(controller.snapshot(), Some(&prior));
    assert!(controller.receive_result(ReplayAnalysisResult {
        generation: request.generation,
        request_id: id,
        outcome: ReplayAnalysisOutcome::Rejected("seek refused".into()),
    }));
    assert_eq!(controller.snapshot(), Some(&prior));
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("seek refused")
    );
    assert!(
        !controller
            .accept_timeline(ReplaySessionGeneration(2), snapshot())
            .expect("replay analysis test fixture")
    );
}

#[test]
fn generation_change_clears_pending_requests_and_rejects_old_results() {
    let mut controller = controller();
    let id = controller
        .request_playback(true)
        .expect("replay analysis test fixture");
    let old = dispatched_request(&mut controller);
    assert!(
        controller
            .accept_timeline(ReplaySessionGeneration(4), snapshot())
            .expect("replay analysis test fixture")
    );
    assert!(controller.pending_request().is_none());
    assert!(!controller.receive_result(ReplayAnalysisResult {
        generation: old.generation,
        request_id: id,
        outcome: ReplayAnalysisOutcome::Rejected("stale".into()),
    }));
    assert_eq!(controller.gate(), ReplayTransportGate::Connected);
}

#[test]
fn export_pending_success_and_error_keep_original_and_derived_distinct() {
    let mut controller = controller();
    controller
        .request_set_range(SensorTimeRange::new(130, 190).expect("replay analysis test fixture"))
        .expect("replay analysis test fixture");
    let range_request = dispatched_request(&mut controller);
    let mut response = snapshot();
    response.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    assert!(applied(&mut controller, &range_request, response));
    controller
        .add_filter(ReplayFilterKind::Polarity)
        .expect("replay analysis test fixture");
    let filters_id = controller
        .request_apply_filters()
        .expect("replay analysis test fixture");
    let filters_request = dispatched_request(&mut controller);
    assert_eq!(filters_request.request_id, filters_id);
    let mut filtered_snapshot = snapshot();
    filtered_snapshot.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    filtered_snapshot.filters = controller
        .draft_filters()
        .expect("replay analysis test fixture")
        .clone();
    assert!(applied(
        &mut controller,
        &filters_request,
        filtered_snapshot
    ));
    let original_id = controller
        .request_export_clip(ClipExportMode::OriginalEvents)
        .expect("replay analysis test fixture");
    let original = dispatched_request(&mut controller);
    assert_eq!(original.request_id, original_id);
    assert_eq!(
        controller.pending_dispatch_state(),
        Some("Applying replay change")
    );
    let (range, mode, filter_specs, output_path, source_generation) = match &original.operation {
        ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path,
            source_generation,
        } => Some((range, mode, filter_specs, output_path, source_generation)),
        _ => None,
    }
    .expect("clip export was not represented by the typed producer request");
    assert_eq!(
        *range,
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture")
    );
    assert_eq!(*mode, ClipExportMode::OriginalEvents);
    assert!(filter_specs.filters.is_empty());
    assert_eq!(
        output_path.parent(),
        Some(PathBuf::from("/exports").as_path())
    );
    assert_eq!(*source_generation, ReplaySessionGeneration(3));
    assert!(controller.receive_result(ReplayAnalysisResult {
        generation: original.generation,
        request_id: original.request_id,
        outcome: ReplayAnalysisOutcome::Exported(clip_receipt(&original, "[]")),
    }));
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("Exported Original events")
    );
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("[130 µs, 190 µs) · 24 events · 2 triggers · 256 B")
    );
    let derived_id = controller
        .request_export_clip(ClipExportMode::FilteredDerived)
        .expect("replay analysis test fixture");
    let derived = dispatched_request(&mut controller);
    assert_eq!(derived.request_id, derived_id);
    assert!(controller.receive_result(ReplayAnalysisResult {
        generation: derived.generation,
        request_id: derived.request_id,
        outcome: ReplayAnalysisOutcome::ExportFailed("writer rejected the clip".into()),
    }));
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("Filtered derived clip export failed")
    );
    let original = controller
        .snapshot()
        .expect("replay analysis test fixture")
        .timeline
        .source_path
        .clone();
    assert_eq!(original, PathBuf::from("/recordings/source.mcap"));
}

#[test]
fn clip_progress_and_cancel_are_correlated_to_the_pending_export() {
    let mut controller = controller();
    let range = SensorTimeRange::new(130, 190).expect("replay analysis test fixture");
    controller
        .request_set_range(range)
        .expect("replay analysis test fixture");
    let range_request = dispatched_request(&mut controller);
    let mut selected_snapshot = snapshot();
    selected_snapshot.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    assert!(applied(&mut controller, &range_request, selected_snapshot));
    let export_id = controller
        .request_export_clip(ClipExportMode::OriginalEvents)
        .expect("replay analysis test fixture");
    let export = dispatched_request(&mut controller);
    let progress = ClipExportProgress {
        input_events: 20,
        input_triggers: 4,
        selected_events: 16,
        selected_triggers: 3,
        decoded_sensor_bytes: 1024,
        output_payload_bytes: 768,
    };
    assert!(controller.receive_progress(ReplayAnalysisProgressEvent {
        generation: export.generation,
        request_id: export_id,
        progress: progress.clone(),
    }));
    assert_eq!(controller.export_progress(), Some(&progress));
    assert!(controller.last_message().expect("replay analysis test fixture").contains(
        "Clip export · input 20 events / 4 triggers · selected 16 events / 3 triggers · 1 KiB decoded · 768 B output."
    ));
    assert!(controller.can_cancel_export());
    controller
        .request_cancel_export()
        .expect("replay analysis test fixture");
    assert!(controller.export_cancel_requested());
    assert_eq!(
        controller.take_export_cancel_requests(),
        vec![ReplayExportCancelRequest {
            generation: export.generation,
            export_request_id: export_id,
        }]
    );
    assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
        generation: export.generation,
        request_id: ReplayRequestId(export_id.0 + 1),
        progress: progress.clone(),
    }));
    let regressive = ClipExportProgress {
        input_events: 19,
        ..progress
    };
    assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
        generation: export.generation,
        request_id: export_id,
        progress: regressive,
    }));
    assert!(controller.receive_result(ReplayAnalysisResult {
        generation: export.generation,
        request_id: export_id,
        outcome: ReplayAnalysisOutcome::ExportCancelled("cancel acknowledged".into()),
    }));
    assert!(controller.pending_request().is_none());
    assert!(!controller.export_cancel_requested());
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("clip export was cancelled")
    );
}

#[test]
fn export_rejects_invalid_ranges_and_receipts_that_target_the_source() {
    let mut controller = controller();
    assert_eq!(
        controller.request_export_clip(ClipExportMode::OriginalEvents),
        Err(ReplayControllerError::NoSelection)
    );
    controller
        .request_set_range(SensorTimeRange::new(130, 190).expect("replay analysis test fixture"))
        .expect("replay analysis test fixture");
    let range_request = dispatched_request(&mut controller);
    let mut response = snapshot();
    response.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    assert!(applied(&mut controller, &range_request, response));
    controller
        .request_export_clip(ClipExportMode::OriginalEvents)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    let mut receipt = clip_receipt(&request, "[]");
    receipt.output_path = request.input_path.clone();
    assert!(controller.receive_result(ReplayAnalysisResult {
        generation: request.generation,
        request_id: request.request_id,
        outcome: ReplayAnalysisOutcome::Exported(receipt),
    }));
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("export result does not match the selected clip")
    );
}

#[test]
fn live_source_session_and_recording_context_lock_every_request() {
    let mut controller = controller();
    controller.set_host_context(ReplayHostContext {
        source: Source::Camera,
        live_session_active: true,
        live_recording_active: true,
        replay_session_active: false,
        source_generation: None,
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert_eq!(controller.gate(), ReplayTransportGate::ReplayOnly);
    assert_eq!(
        controller.request_seek(180),
        Err(ReplayControllerError::ReplayOnly)
    );
    assert!(controller.snapshot().is_none());
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: true,
        live_recording_active: false,
        replay_session_active: true,
        source_generation: Some(1),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert_eq!(controller.gate(), ReplayTransportGate::LiveSession);
    assert_eq!(
        controller.request_playback(true),
        Err(ReplayControllerError::LiveSessionLocked)
    );
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: true,
        replay_session_active: true,
        source_generation: Some(1),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert_eq!(controller.gate(), ReplayTransportGate::LiveRecording);
    assert_eq!(
        controller.request_step_backward(),
        Err(ReplayControllerError::LiveRecordingLocked)
    );
}

#[test]
fn replay_session_source_generation_tears_down_stale_connection_and_results() {
    let mut controller = controller();
    let request_id = controller
        .request_playback(true)
        .expect("replay analysis test fixture");
    let stale_request = dispatched_request(&mut controller);
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: false,
        replay_session_active: true,
        source_generation: Some(2),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert_eq!(controller.gate(), ReplayTransportGate::Connecting);
    assert!(controller.snapshot().is_none());
    assert!(controller.pending_request().is_none());
    assert!(!controller.receive_result(ReplayAnalysisResult {
        generation: stale_request.generation,
        request_id,
        outcome: ReplayAnalysisOutcome::Rejected("old source response".into()),
    }));
    assert!(
        !controller
            .accept_timeline_for_source(1, ReplaySessionGeneration(4), snapshot())
            .expect("replay analysis test fixture")
    );
    assert!(
        controller
            .accept_timeline_for_source(2, ReplaySessionGeneration(4), snapshot())
            .expect("replay analysis test fixture")
    );
    assert_eq!(controller.gate(), ReplayTransportGate::Connected);
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: false,
        replay_session_active: false,
        source_generation: Some(2),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert_eq!(controller.gate(), ReplayTransportGate::Inactive);
    assert!(controller.snapshot().is_none());
    assert!(controller.last_message().is_none());
}

#[test]
fn replay_controller_errors_preserve_typed_sources() {
    let rate_error = ReplayControllerError::InvalidParameters(ReplayParameterError::PlaybackRate {
        source: event_filters::PlaybackRateError,
    });
    assert!(matches!(
        &rate_error,
        ReplayControllerError::InvalidParameters(ReplayParameterError::PlaybackRate { .. })
    ));
    assert!(std::error::Error::source(&rate_error).is_some());
    let filter_error = ReplayControllerError::InvalidFilter {
        source: FilterError::TemporalRangeOutsideReplay,
    };
    let filter_source = std::error::Error::source(&filter_error);
    assert!(filter_source.is_some());
    let range_error = ReplayControllerError::from(PlaybackSelectionError::SelectionOutsideBounds);
    assert!(matches!(
        &range_error,
        ReplayControllerError::InvalidRange(ReplayRangeError::PlaybackSelection {
            source: PlaybackSelectionError::SelectionOutsideBounds
        })
    ));
    assert!(std::error::Error::source(&range_error).is_some());
    let snapshot_error =
        ReplayControllerError::InvalidSnapshot(ReplaySnapshotError::TimelineUnavailable);
    assert_eq!(
        snapshot_error.to_string(),
        "This recording's timeline is unavailable. Try opening it again."
    );
}

#[test]
fn rejection_counts_reconcile_per_filter_in_order_and_total() {
    let mut snapshot = snapshot();
    snapshot.filters = ReplayFilterChain {
        filters: vec![ReplayFilterSpec::Polarity(PolarityFilter {
            include_on: true,
            include_off: false,
        })],
    };
    snapshot.filter_counts = Some(ReplayFilterCounts {
        input_count: 10,
        retained_count: 6,
        rejected_count: 4,
        stages: vec![ReplayFilterStageCounts {
            filter: ReplayFilterKind::Polarity,
            input_count: 10,
            retained_count: 6,
            rejected_count: 4,
        }],
    });
    snapshot.validate().expect("valid filter counts");
    snapshot
        .filter_counts
        .as_mut()
        .expect("replay analysis test fixture")
        .stages
        .first_mut()
        .expect("filter stage")
        .rejected_count = 3;
    assert_eq!(
        snapshot.validate(),
        Err(ReplayControllerError::InvalidSnapshot(
            ReplaySnapshotError::FilterStageMismatch
        ))
    );
}

#[test]
fn timeline_geometry_clamps_window_coordinates_and_rejects_unlaid_out_tracks() {
    let geometry = TimelineTrackGeometry {
        left: 412.0,
        width: 250.0,
    };
    assert_eq!(
        geometry
            .fraction(412.0)
            .expect("replay analysis test fixture"),
        0.0
    );
    assert_eq!(
        geometry
            .fraction(537.0)
            .expect("replay analysis test fixture"),
        0.5
    );
    assert_eq!(
        geometry
            .fraction(662.0)
            .expect("replay analysis test fixture"),
        1.0
    );
    assert_eq!(
        geometry
            .fraction(-200.0)
            .expect("replay analysis test fixture"),
        0.0
    );
    assert_eq!(
        geometry
            .fraction(2000.0)
            .expect("replay analysis test fixture"),
        1.0
    );
    assert!(matches!(
        TimelineTrackGeometry::default().fraction(10.0),
        Err(ReplayControllerError::InvalidParameters(
            ReplayParameterError::TimelineLayoutUnavailable
        ))
    ));
    assert!(matches!(
        geometry.fraction(f32::NAN),
        Err(ReplayControllerError::InvalidParameters(
            ReplayParameterError::TimelineLayoutUnavailable
        ))
    ));
}

#[gpui::test]
async fn laid_out_track_scrubs_using_its_actual_canvas_bounds(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    panel.update(window_cx, |panel, cx| {
        let geometry = panel.track_geometry.get();
        assert!(geometry.width > 0.0);
        panel
            .controller
            .begin_scrub()
            .expect("replay analysis test fixture");
        panel
            .scrub_at_x(geometry.left + geometry.width / 4.0, cx)
            .expect("replay analysis test fixture");
        assert_eq!(panel.controller.scrub_target_us(), Some(150));
        assert_eq!(
            panel
                .controller
                .pending_request()
                .expect("replay analysis test fixture")
                .operation,
            ReplayOperation::Seek {
                sensor_time_us: 150,
                reset_temporal_state: true,
            }
        );
        panel
            .controller
            .release_scrub()
            .expect("replay analysis test fixture");
        let requests = panel.take_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            first_request(&requests).operation,
            ReplayOperation::Seek {
                sensor_time_us: 150,
                reset_temporal_state: true,
            }
        );
    });
}

#[gpui::test]
async fn mounted_nonzero_duration_track_emits_exact_seek_targets_after_resize(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    let mut recording = snapshot();
    recording.timeline.sensor_time_range =
        SensorTimeBounds::new(1_708_000, 66_451_259).expect("replay analysis test fixture");
    recording.timeline.cursor_us = 1_708_000;
    recording.timeline.previous_step_target_us = None;
    recording.timeline.next_step_target_us = Some(34_079_630);
    recording.validate().expect("replay analysis test fixture");

    for (width, height) in [(640.0, 480.0), (1024.0, 768.0), (1440.0, 900.0)] {
        window_cx.simulate_resize(gpui::size(px(width), px(height)));
        for (fraction, expected) in [
            (0.0, 1_708_000),
            (0.25, 17_893_815),
            (0.5, 34_079_630),
            (0.75, 50_265_444),
            (1.0, 66_451_259),
        ] {
            panel.update(window_cx, |panel, cx| {
                panel.controller = controller();
                panel
                    .controller
                    .accept_timeline(ReplaySessionGeneration(4), recording.clone())
                    .expect("replay analysis test fixture");
                cx.notify();
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            let track = window_cx
                .debug_bounds("replay-timeline-track")
                .expect("replay analysis test fixture");
            let scrubber = window_cx
                .debug_bounds("replay-timeline-scrubber")
                .expect("replay analysis test fixture");
            let target = gpui::point(
                scrubber.origin.x + scrubber.size.width * fraction,
                scrubber.center().y,
            );
            window_cx.simulate_mouse_move(scrubber.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                scrubber.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_move(target, MouseButton::Left, gpui::Modifiers::default());
            window_cx.simulate_mouse_up(target, MouseButton::Left, gpui::Modifiers::default());
            panel.read_with(window_cx, |panel, _| {
                assert_eq!(panel.controller.scrub_target_us(), Some(expected));
                assert_eq!(
                    panel
                        .controller
                        .pending_request()
                        .expect("replay analysis test fixture")
                        .operation,
                    ReplayOperation::Seek {
                        sensor_time_us: expected,
                        reset_temporal_state: true,
                    },
                );
                let geometry = panel.track_geometry.get();
                assert_eq!(geometry.left, f32::from(track.origin.x));
                assert_eq!(geometry.width, f32::from(track.size.width));
            });
        }
    }
}

#[gpui::test]
async fn mounted_timeline_keyboard_seeks_end_and_escape_restores_drag_start(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|window, cx| {
        let panel = ReplayAnalysisPanel::new(cx);
        panel.focus_handle.focus(window, cx);
        panel
    });
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
    window_cx.update(|window, app| focus_handle.focus(window, app));
    press_and_release_keys(window_cx, "end");
    let request = panel.update(window_cx, |panel, _| {
        panel
            .take_requests()
            .pop()
            .expect("replay analysis test fixture")
    });
    assert_eq!(
        request.operation,
        ReplayOperation::Seek {
            sensor_time_us: 300,
            reset_temporal_state: true,
        }
    );

    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel
            .controller
            .begin_scrub()
            .expect("replay analysis test fixture");
        panel
            .controller
            .update_scrub(150)
            .expect("replay analysis test fixture");
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.update(|window, app| focus_handle.focus(window, app));
    press_and_release_keys(window_cx, "escape");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.controller.scrub_target_us(), Some(200));
        assert_eq!(
            panel
                .controller
                .pending_request()
                .expect("replay analysis test fixture")
                .operation,
            ReplayOperation::Seek {
                sensor_time_us: 200,
                reset_temporal_state: true,
            }
        );
    });
}

#[gpui::test]
async fn panel_dispatch_failure_releases_pending_request(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel
            .controller
            .request_seek(250)
            .expect("replay analysis test fixture");
        panel.dispatch_requests(&crate::process_supervisor::Supervisor::new(), cx);
        assert!(panel.controller.pending_request().is_none());
        assert!(panel.controller.can_edit_filters());
        assert!(matches!(
            panel.controller.request,
            ReplayRequestState::Failed { .. }
        ));
        assert!(
            panel
                .controller
                .last_message()
                .expect("replay analysis test fixture")
                .contains("not delivered")
        );
        assert!(panel.take_requests().is_empty());
        panel
            .controller
            .request_playback(true)
            .expect("request playback after dispatch failure");
    });
}

#[gpui::test]
async fn constructed_native_panel_uses_replay_only_gate_outside_replay_session(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let view_state = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(view_state.0, ReplayTransportGate::ReplayOnly);
    assert!(!view_state.1);
    assert!(
        view_state
            .2
            .contains("Replay controls need a replay recording")
    );
}

#[gpui::test]
async fn mounted_workspace_keeps_rerun_and_filter_actions_visible_without_a_nested_scroll(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel.filter_drawer = FilterDrawerState::Open;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let track = window_cx
        .debug_bounds("replay-timeline-track")
        .expect("replay analysis test fixture");
    let rem_size = window_cx.update(|window, _app| window.rem_size());
    assert_eq!(
        track.size.height,
        gpui::Rems(ui_design::TIMELINE_TRACK_HEIGHT_REM).to_pixels(rem_size)
    );
    for id in [
        "replay-compact-actions",
        "replay-native-analysis",
        "replay-filter-rail",
        "replay-filter-action-bar",
        "replay-filter-apply",
        "replay-filter-reset",
        "replay-filter-bypass",
        "replay-filter-counts",
        "replay-secondary-tools-toggle",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "{id} must be visible in the normal replay workspace"
        );
    }
    assert!(
        window_cx
            .debug_bounds("replay-secondary-tools-content")
            .is_none()
    );
    assert!(window_cx.debug_bounds("replay-export-clip").is_none());
    let disclosure = window_cx
        .debug_bounds("replay-secondary-tools-toggle")
        .expect("replay analysis test fixture");
    assert!(disclosure.size.height > px(0.));
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::ToggleSecondaryTools, cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(
        panel.read_with(window_cx, |panel, _| panel.secondary_tools.is_open()),
        "the export and details disclosure should open"
    );
    for id in [
        "replay-secondary-tools-content",
        "replay-export-clip",
        "replay-native-array-export",
        "replay-technical-details",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "secondary tool {id} should appear in its own disclosure"
        );
    }
    let resized_track = window_cx
        .debug_bounds("replay-timeline-track")
        .expect("replay analysis test fixture");
    assert_eq!(
        resized_track.size.height,
        gpui::Rems(ui_design::TIMELINE_TRACK_HEIGHT_REM).to_pixels(rem_size)
    );
    assert!(
        window_cx.debug_bounds("replay-filter-apply").is_some(),
        "the filter action bar must not move behind the disclosure"
    );
}

#[gpui::test]
async fn native_event_controls_open_the_source_without_starting_capture_replay(
    cx: &mut TestAppContext,
) {
    let source = temporary_mcap("native-controls");
    let (viewer_root, viewer_app) = fake_rerun_application("native-controls");
    let (panel, window_cx) = cx.add_window_view(move |_, cx| {
        ReplayAnalysisPanel::new_with_rerun_application(cx, viewer_app)
    });
    assert!(!panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
    let mut host = ReplayHostContext {
        source: Source::Replay,
        replay_session_active: true,
        source_generation: Some(1),
        export_directory: PathBuf::from("/exports"),
        ..Default::default()
    };
    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(host.clone(), cx);
        panel.set_native_source_path(Some(source.clone()), cx);
    });
    assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
    host.recording_active = true;
    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(host.clone(), cx);
        assert!(!panel.native_job_enabled());
        panel.activate(PanelAction::AnalyzeNativeReplay, cx);
        assert_eq!(
            panel.native_event_job.snapshot().status,
            native_event_job::NativeEventJobStatus::Idle
        );
        assert_eq!(
            panel.message.as_deref(),
            Some("Stop recording before opening Rerun or exporting event arrays.")
        );
        panel.activate(PanelAction::ExportNativeReplay, cx);
        assert_eq!(
            panel.native_event_job.snapshot().status,
            native_event_job::NativeEventJobStatus::Idle
        );
    });
    host.recording_active = false;
    host.replay_session_active = false;
    panel.update(window_cx, |panel, cx| panel.set_host_context(host, cx));
    assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
    assert!(!panel.read_with(window_cx, |panel, _| panel.rerun_link.enabled()));

    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    remove_fixture_file(&source);
    remove_fixture_dir(&viewer_root);
}

#[test]
fn rerun_details_disclose_exact_rows_sampling_window_and_display_capacities() {
    let selected = rerun_details_text(
        Some(native_event_job::NativeEventJobKind::InspectInterval {
            start_us: 1_000_000,
            end_us_exclusive: 2_000_000,
            roi: None,
        }),
        "/recordings/fixture.mcap",
    );
    assert!(
        selected.contains("Sensor interval · [1 s, 2 s)"),
        "{selected}"
    );
    assert!(selected.contains("span 1 s"), "{selected}");
    assert!(selected.contains("stride 1"), "{selected}");
    assert!(
        selected.contains(&format!(
            "capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity"
        )),
        "{selected}"
    );
    assert!(
        selected.contains(&format!("{MAX_DISPLAYED_TRIGGER_EDGES} trigger edges")),
        "{selected}"
    );
    assert!(
        selected.contains("selecting logged event rows, not summed snapshots"),
        "{selected}"
    );
    let overview = rerun_details_text(None, "/recordings/fixture.mcap");
    assert!(
        overview.contains("Bounded overview sample per polarity across the whole recording"),
        "{overview}"
    );
    assert!(
        overview.contains(&format!(
            "stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity"
        )),
        "{overview}"
    );
    assert!(
        overview.contains("All decoded events in each 50 ms window"),
        "{overview}"
    );
    assert!(
        overview.contains("selecting logged event rows, not summed snapshots"),
        "{overview}"
    );
    let full = rerun_details_text(
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun {
            start_us: 0,
            roi: None,
        }),
        "/recordings/fixture.mcap",
    );
    assert!(full.contains("beginning of the recording"), "{full}");
    assert!(full.contains("across the whole recording"), "{full}");
    let cursor = rerun_details_text(
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun {
            start_us: 1_234_567,
            roi: None,
        }),
        "/recordings/fixture.mcap",
    );
    assert!(cursor.contains("Start · 1.23 s sensor time"), "{cursor}");
    assert!(cursor.contains("from the current position"), "{cursor}");
    let roi_selected = rerun_details_text(
        Some(native_event_job::NativeEventJobKind::InspectInterval {
            start_us: 1_000_000,
            end_us_exclusive: 1_650_000,
            roi: Some(SpatialRoi::new(608, 328, 672, 392).expect("replay analysis test fixture")),
        }),
        "/recordings/fixture.mcap",
    );
    assert!(
        roi_selected.contains("Spatial ROI · X [608, 672) · Y [328, 392) px"),
        "{roi_selected}"
    );
}

#[gpui::test]
async fn open_in_rerun_forwards_active_spatial_roi_and_selected_range(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        assert_eq!(panel.active_spatial_roi(), None);
        panel.set_spatial_roi(
            SpatialROIFilter {
                x_min: 600,
                y_min: 320,
                x_max_exclusive: 664,
                y_max_exclusive: 384,
            },
            cx,
        );
        assert_eq!(
            panel.active_spatial_roi(),
            Some(SpatialRoi::new(600, 320, 664, 384).expect("replay analysis test fixture"))
        );
    });
}

#[gpui::test]
async fn rerun_details_are_disclosed_without_repeating_success_or_hiding_errors(
    cx: &mut TestAppContext,
) {
    use native_event_job::{NativeEventJobKind, NativeEventJobStatus};

    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel.secondary_tools = Disclosure::Expanded;
        panel.native_source_path = Some(PathBuf::from("/recordings/fixture.mcap"));
        panel.native_event_job_snapshot.kind = Some(NativeEventJobKind::AnalyzeRerun {
            start_us: 200,
            roi: None,
        });
        panel.native_event_job_snapshot.status = NativeEventJobStatus::Completed {
            summary: "Rerun opened independently. Its importer owns loading.".into(),
        };
        assert_eq!(panel.rerun_status_label(), "Opened · Independent");
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(
        window_cx
            .debug_bounds("replay-rerun-clock-status")
            .is_some()
    );
    assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
    assert!(window_cx.debug_bounds("replay-native-job-status").is_none());
    assert!(
        window_cx
            .debug_bounds("replay-native-job-destination")
            .is_none()
    );
    assert!(
        window_cx
            .debug_bounds("replay-native-array-export")
            .is_some()
    );

    for expanded in [true, false] {
        let button = window_cx
            .debug_bounds("replay-rerun-details-toggle")
            .expect("replay analysis test fixture");
        window_cx.simulate_mouse_move(button.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            button.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            button.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert_eq!(
            panel.read_with(window_cx, |panel, _| panel
                .overlay_is(PanelOverlay::RerunDetails)),
            expanded
        );
        assert_eq!(
            window_cx.debug_bounds("replay-rerun-details").is_some(),
            expanded
        );
    }

    panel.update(window_cx, |panel, cx| {
        panel.native_event_job_snapshot.status = NativeEventJobStatus::Failed {
            message: "Cannot read the selected recording. Choose an existing MCAP.".into(),
        };
        assert_eq!(panel.rerun_status_label(), "Could not open");
        assert!(!panel.overlay_is(PanelOverlay::RerunDetails));
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-native-job-status").is_some());
    assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
}

#[gpui::test]
async fn constructed_native_panel_renders_inactive_and_failed_replay_states(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let idle_camera = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(idle_camera.0, ReplayTransportGate::ReplayOnly);
    assert!(!idle_camera.1);
    assert!(!idle_camera.2.contains("not connected"));

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                live_session_active: false,
                live_recording_active: false,
                replay_session_active: true,
                source_generation: None,
                replay_analysis_error: None,
                replay_completed: false,
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
            },
            cx,
        );
    });
    let connecting = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(connecting.0, ReplayTransportGate::Connecting);
    assert!(!connecting.1);
    assert!(connecting.2.contains("Preparing replay"));

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                live_session_active: false,
                live_recording_active: false,
                replay_session_active: false,
                source_generation: Some(1),
                replay_analysis_error: None,
                replay_completed: false,
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
            },
            cx,
        );
    });
    let inactive = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(inactive.0, ReplayTransportGate::Inactive);
    assert!(!inactive.1);
    assert!(inactive.2.contains("Open a recording"));
    assert!(!inactive.2.contains("not connected"));

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                live_session_active: false,
                live_recording_active: false,
                replay_session_active: false,
                source_generation: Some(1),
                replay_analysis_error: None,
                replay_completed: true,
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
            },
            cx,
        );
    });
    let completed = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(completed.0, ReplayTransportGate::Inactive);
    assert!(!completed.1);
    assert!(completed.2.contains("Replay finished"));
    assert!(completed.2.contains("Replay from Start"));
    assert!(!completed.2.contains("Replay could not open"));

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                live_session_active: false,
                live_recording_active: false,
                replay_session_active: false,
                source_generation: Some(1),
                replay_analysis_error: Some("invalid MCAP header".into()),
                replay_completed: false,
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
            },
            cx,
        );
    });
    let failed = panel.read_with(window_cx, |panel, _| {
        (
            panel.controller.gate(),
            panel.controller.can_interact(),
            panel.gate_text(),
        )
    });
    assert_eq!(failed.0, ReplayTransportGate::Failed);
    assert!(!failed.1);
    assert!(failed.2.contains("Replay could not open"));
    assert!(failed.2.contains("Choose the recording again"));
}

#[gpui::test]
async fn focused_timeline_keyboard_activation_queues_the_sensor_time_step(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let focused = window_cx.update(|window, app| {
        panel.update(app, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: true,
                    source_generation: Some(1),
                    replay_analysis_error: None,
                    replay_completed: false,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
            panel
                .accept_timeline(ReplaySessionGeneration(3), snapshot(), cx)
                .expect("replay analysis test fixture");
            panel.focus_handle.focus(window, cx);
            panel.focus_handle.is_focused(window)
        })
    });
    assert!(focused);
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.simulate_keystrokes(".");
    let pending = panel.read_with(window_cx, |panel, _| {
        panel.controller.pending_request().cloned()
    });
    assert_eq!(
        pending.map(|request| request.operation),
        Some(ReplayOperation::StepForward {
            from_sensor_time_us: 200,
            to_sensor_time_us: 220,
            reset_temporal_state: true,
        })
    );
}

#[gpui::test]
async fn focused_timeline_space_toggles_playback(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
    window_cx.update(|window, app| focus_handle.focus(window, app));
    window_cx.simulate_keystrokes("space");
    panel.update(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .pending_request()
                .map(|request| &request.operation),
            Some(&ReplayOperation::SetPlayback { playing: true })
        );
    });
}

#[gpui::test]
async fn focused_timeline_youtube_seeks_clamp_to_the_recording_bounds(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
    window_cx.update(|window, app| focus_handle.focus(window, app));
    window_cx.simulate_keystrokes("right");
    panel.update(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .pending_request()
                .map(|request| &request.operation),
            Some(&ReplayOperation::Seek {
                sensor_time_us: 300,
                reset_temporal_state: true,
            })
        );
    });
    panel.update(window_cx, |panel, cx| {
        panel.controller.request = ReplayRequestState::Idle;
        panel.controller.seek_settle_target_us = None;
        panel
            .controller
            .connected
            .as_mut()
            .expect("replay analysis test fixture")
            .1
            .timeline
            .cursor_us = 200;
        panel
            .playback_shortcuts
            .replace(PlaybackAction::SeekForwardLong, "n")
            .expect("replay analysis test fixture");
        cx.notify();
    });
    window_cx.simulate_keystrokes("n");
    panel.update(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .pending_request()
                .map(|request| &request.operation),
            Some(&ReplayOperation::Seek {
                sensor_time_us: 300,
                reset_temporal_state: true,
            })
        );
    });
}

#[test]
fn rerun_short_reasons_name_the_cause_and_next_check() {
    assert_eq!(
        rerun_short_reason(
            "The packaged Rerun viewer is missing its Rerun executable. Reinstall Prophesee Capture."
        ),
        "check Rerun app"
    );
    assert_eq!(
        rerun_short_reason("The replay MCAP is missing at /tmp/a.mcap. Reselect the recording."),
        "check source"
    );
    assert_eq!(
        rerun_short_reason("Another event job is still running. Cancel it or wait."),
        "job running"
    );
    assert_eq!(
        rerun_short_reason("Stop recording before opening Rerun."),
        "stop recording"
    );
    assert_eq!(
        rerun_short_reason("Open a validated replay recording to inspect it in Rerun."),
        "no recording"
    );
    assert_eq!(
        rerun_short_reason("Switch to Replay and open a recording to inspect it in Rerun."),
        "replay only"
    );
}

#[test]
fn filter_summaries_and_counts_preserve_half_open_units_and_exact_values() {
    let temporal = temporal_chain();
    assert_eq!(
        temporal.filters.first().expect("temporal filter").summary(),
        "[120 µs, 300 µs)"
    );
    let roi = ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
        x_min: 0,
        y_min: 0,
        x_max_exclusive: 1280,
        y_max_exclusive: 720,
    });
    assert_eq!(roi.summary(), "X [0, 1280) · Y [0, 720) px");
    let polarity = ReplayFilterSpec::Polarity(PolarityFilter {
        include_on: true,
        include_off: false,
    });
    assert_eq!(polarity.summary(), "ON only");
    let (total, stages) = filter_count_lines(&temporal_counts());
    assert_eq!(
        total,
        "Applied counts · input 10.0 k · retained 6.0 k · rejected 4.0 k"
    );
    assert_eq!(
        stages,
        vec!["Temporal range · 6.0 k kept · 4.0 k rejected".to_string()]
    );
    assert_eq!(format_duration_us(0), "0 ms");
    assert_eq!(format_duration_us(1_500_000_000_000), "17d 8h 40m");
    assert_eq!(
        format_bounds(
            SensorTimeBounds::new(1_500_000_000_000, 1_500_000_001_000)
                .expect("replay analysis test fixture")
        ),
        "17d 8h 40m – 17d 8h 40m inclusive · span 1 ms"
    );
    assert_eq!(
        format_range(
            SensorTimeRange::new(1_500_000_000_000, 1_500_500_000_000)
                .expect("replay analysis test fixture")
        ),
        "[17d 8h 40m, 17d 8h 48m) · length 8m 20s"
    );
}

#[gpui::test]
async fn mounted_filter_action_bar_stays_outside_the_scrolling_chain(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel.filter_drawer = FilterDrawerState::Open;
        for kind in [
            ReplayFilterKind::TemporalRange,
            ReplayFilterKind::SpatialRoi,
            ReplayFilterKind::Polarity,
            ReplayFilterKind::PerPixelRefractory,
            ReplayFilterKind::SpatiotemporalNeighbor,
        ] {
            panel
                .controller
                .add_filter(kind)
                .expect("replay analysis test fixture");
        }
        panel.selected_filter = Some(0);
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let chain = window_cx
        .debug_bounds("replay-filter-chain")
        .expect("replay analysis test fixture");
    let action_bar = window_cx
        .debug_bounds("replay-filter-action-bar")
        .expect("replay analysis test fixture");
    assert!(
        action_bar.bottom() <= chain.origin.y + px(1.),
        "the action bar must stay above the scrolling list"
    );
    assert!(
        chain.size.height
            <= gpui::Rems(ui_design::FILTER_CHAIN_MAX_HEIGHT_REM)
                .to_pixels(window_cx.update(|window, _app| window.rem_size()))
                + px(1.)
    );
    for id in [
        "replay-filter-apply",
        "replay-filter-reset",
        "replay-filter-bypass",
    ] {
        let bounds = window_cx
            .debug_bounds(id)
            .expect("replay analysis test fixture");
        assert!(
            bounds.bottom() <= chain.origin.y + px(1.),
            "{id} must not sit inside the chain scroller"
        );
    }
    let initial_editor = window_cx
        .debug_bounds("replay-filter-editor")
        .expect("replay analysis test fixture");
    assert!(initial_editor.size.height > px(0.));
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::SelectFilter(4), cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let chain = window_cx
        .debug_bounds("replay-filter-chain")
        .expect("replay analysis test fixture");
    let visible_rows = [
        "replay-filter-row-0",
        "replay-filter-row-1",
        "replay-filter-row-2",
        "replay-filter-row-3",
        "replay-filter-row-4",
    ]
    .into_iter()
    .filter_map(|id| window_cx.debug_bounds(id).map(|bounds| (id, bounds)))
    .collect::<Vec<_>>();
    assert_eq!(visible_rows.len(), 5, "rows: {visible_rows:?}");
    let row = window_cx
        .debug_bounds("replay-filter-row-4")
        .expect("replay analysis test fixture");
    let fully_visible =
        row.origin.y >= chain.origin.y - px(1.) && row.bottom() <= chain.bottom() + px(1.);
    let top_aligned = (row.origin.y - chain.origin.y).abs() <= px(1.);
    assert!(
        fully_visible || (row.size.height > chain.size.height && top_aligned),
        "selecting the last filter must reveal it: chain {chain:?}, row {row:?}, rows {visible_rows:?}, top {}, bottom {}",
        panel.read_with(window_cx, |panel, _| panel.filter_scroll.top_item()),
        panel.read_with(window_cx, |panel, _| panel.filter_scroll.bottom_item()),
    );
    let editor = window_cx
        .debug_bounds("replay-filter-editor")
        .expect("replay analysis test fixture");
    assert!(editor.origin.y >= chain.origin.y);
    assert!(
        window_cx.debug_bounds("replay-filter-apply").is_some(),
        "Apply stays visible while the chain scrolls"
    );
    panel.update(window_cx, |panel, cx| {
        panel.filter_scroll.scroll_to_item(0);
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let focus = panel.read_with(window_cx, |panel, _| {
        panel
            .filter_row_focus
            .get(4)
            .expect("filter row focus")
            .clone()
    });
    window_cx.update(|window, app| focus.focus(window, app));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let chain = window_cx
        .debug_bounds("replay-filter-chain")
        .expect("replay analysis test fixture");
    let row = window_cx
        .debug_bounds("replay-filter-row-4")
        .expect("replay analysis test fixture");
    let fully_visible =
        row.origin.y >= chain.origin.y - px(1.) && row.bottom() <= chain.bottom() + px(1.);
    let top_aligned = (row.origin.y - chain.origin.y).abs() <= px(1.);
    assert!(
        fully_visible || (row.size.height > chain.size.height && top_aligned),
        "keyboard focus must reveal the focused filter: chain {chain:?}, row {row:?}"
    );
}

#[gpui::test]
async fn mounted_filter_focus_reveals_editor_and_counts_beside_the_chain(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller_with_applied_temporal_chain();
        panel.selected_filter = Some(0);
        panel.filter_drawer = FilterDrawerState::Open;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let counts = window_cx
        .debug_bounds("replay-filter-counts")
        .expect("replay analysis test fixture");
    let chain = window_cx
        .debug_bounds("replay-filter-chain")
        .expect("replay analysis test fixture");
    assert!(
        counts.bottom() <= chain.origin.y + px(1.),
        "applied counts must sit above the chain without scrolling"
    );
    assert!(window_cx.debug_bounds("replay-filter-editor").is_some());
    let start = window_cx
        .debug_bounds("replay-filter-parameter-0-start-us")
        .expect("replay analysis test fixture");
    assert!(start.size.width > px(0.));
    assert!(
        window_cx
            .debug_bounds("replay-filter-parameter-0-end-us-exclusive")
            .is_some()
    );
    panel.update(window_cx, |panel, cx| {
        panel
            .controller
            .update_filter_parameter(
                ReplayFilterField {
                    index: 0,
                    parameter: FilterParameter::TemporalStart,
                },
                "150",
            )
            .expect("replay analysis test fixture");
        assert!(panel.controller.filters_dirty());
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let apply = window_cx
        .debug_bounds("replay-filter-apply")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(apply.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        apply.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        apply.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    panel.read_with(window_cx, |panel, _| {
        let request = panel
            .controller
            .pending_request()
            .expect("replay analysis test fixture");
        let (filters, preserve_original_events, reset_temporal_state) = match &request.operation {
            ReplayOperation::SetFilters {
                filters,
                preserve_original_events,
                reset_temporal_state,
            } => Some((filters, preserve_original_events, reset_temporal_state)),
            _ => None,
        }
        .expect("expected a typed SetFilters request");
        assert_eq!(
            filters.filters,
            vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: 150,
                end_us_exclusive: 300,
            })]
        );
        assert!(preserve_original_events);
        assert!(reset_temporal_state);
    });
}

#[gpui::test]
async fn mounted_filter_field_keyboard_editing_commits_or_cancels_the_draft(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller_with_applied_temporal_chain();
        panel.selected_filter = Some(0);
        panel.filter_drawer = FilterDrawerState::Open;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let field = window_cx
        .debug_bounds("replay-filter-parameter-0-start-us")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(field.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        field.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        field.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel.editing_filter(),
            Some(ReplayFilterField {
                index: 0,
                parameter: FilterParameter::TemporalStart,
            })
        );
        assert_eq!(panel.filter_edit_buffer(), Some("120"));
    });
    press_and_release_keys(window_cx, "backspace backspace backspace 1 5 0 enter");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.editing_filter(), None);
        assert_eq!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters,
            vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: 150,
                end_us_exclusive: 300,
            })]
        );
        assert!(panel.controller.filters_dirty());
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let field = window_cx
        .debug_bounds("replay-filter-parameter-0-start-us")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(field.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        field.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        field.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    press_and_release_keys(window_cx, "backspace 9 escape");
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.editing_filter(), None);
        assert_eq!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters,
            vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: 150,
                end_us_exclusive: 300,
            })]
        );
    });
}

#[gpui::test]
async fn mounted_filter_off_keeps_its_configuration_and_leaves_the_draft_chain(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller_with_applied_temporal_chain();
        panel.selected_filter = Some(0);
        panel.filter_drawer = FilterDrawerState::Open;
        cx.notify();
    });
    let original = panel.read_with(window_cx, |panel, _| {
        panel
            .controller
            .draft_filters()
            .expect("replay analysis test fixture")
            .filters
            .first()
            .expect("draft filter")
            .clone()
    });
    assert!(!panel.read_with(window_cx, |panel, _| panel.controller.filters_dirty()));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-filter-row-0").is_some());
    assert!(window_cx.debug_bounds("replay-filter-editor").is_some());
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::DisableFilter(0), cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    panel.read_with(window_cx, |panel, _| {
        assert!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters
                .is_empty()
        );
        assert_eq!(panel.disabled_filters.len(), 1);
        assert!(panel.controller.filters_dirty());
        assert_eq!(panel.selected_filter, None);
    });
    assert!(window_cx.debug_bounds("replay-filter-row-0").is_none());
    assert!(
        window_cx
            .debug_bounds("replay-filter-disabled-row-0")
            .is_some()
    );
    assert!(window_cx.debug_bounds("replay-filter-enable-0").is_some());
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::EnableFilter(0), cx);
    });
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters,
            vec![original.clone()]
        );
        assert!(panel.disabled_filters.is_empty());
        assert_eq!(panel.selected_filter, Some(0));
        assert!(!panel.controller.filters_dirty());
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-filter-row-0").is_some());
    assert!(
        window_cx
            .debug_bounds("replay-filter-disabled-row-0")
            .is_none()
    );
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::DisableFilter(0), cx);
        panel.activate(PanelAction::AddFilter(ReplayFilterKind::TemporalRange), cx);
    });
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters,
            vec![original.clone()]
        );
        assert!(panel.disabled_filters.is_empty());
    });
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::DisableFilter(0), cx);
        panel.activate(PanelAction::RemoveDisabledFilter(0), cx);
    });
    panel.read_with(window_cx, |panel, _| {
        assert!(panel.disabled_filters.is_empty());
        assert!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .filters
                .is_empty()
        );
    });
}

#[gpui::test]
async fn mounted_filter_rail_holds_actions_and_bounds_at_minimum_size_and_scaled_text(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    window_cx.update(|window, _app| window.set_rem_size(px(32.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller_with_applied_temporal_chain();
        panel.selected_filter = Some(0);
        panel.filter_drawer = FilterDrawerState::Open;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let panel_bounds = window_cx
        .debug_bounds("replay-analysis-panel")
        .expect("replay analysis test fixture");
    assert!(panel_bounds.size.width <= px(640.));
    let chain = window_cx
        .debug_bounds("replay-filter-chain")
        .expect("replay analysis test fixture");
    let rem_size = window_cx.update(|window, _app| window.rem_size());
    assert!(
        chain.size.height
            <= gpui::Rems(ui_design::FILTER_CHAIN_MAX_HEIGHT_REM).to_pixels(rem_size) + px(1.)
    );
    assert!(
        chain.size.height > px(200.),
        "filter chain must grow with the rem size at 200 percent text"
    );
    for id in [
        "replay-filter-apply",
        "replay-filter-reset",
        "replay-filter-bypass",
        "replay-filter-editor",
        "replay-native-analysis",
    ] {
        let bounds = window_cx
            .debug_bounds(id)
            .expect("replay analysis test fixture");
        assert!(bounds.size.width > px(0.), "{id} has no width");
        assert!(bounds.size.height > px(0.), "{id} has no height");
        assert!(bounds.origin.x >= panel_bounds.origin.x - px(1.));
        assert!(
            bounds.right() <= panel_bounds.right() + px(1.),
            "{id} escaped the panel: {bounds:?} in {panel_bounds:?}"
        );
    }
    let apply = window_cx
        .debug_bounds("replay-filter-apply")
        .expect("replay analysis test fixture");
    assert!(
        apply.bottom() <= chain.origin.y + px(1.),
        "Apply must stay above the chain at 200 percent text"
    );
    let editor = window_cx
        .debug_bounds("replay-filter-editor")
        .expect("replay analysis test fixture");
    assert!(editor.origin.x >= panel_bounds.origin.x);
    assert!(editor.right() <= panel_bounds.right() + px(1.));
}

#[gpui::test]
async fn mounted_filter_reorder_keeps_the_edited_filter_selected(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel
            .controller
            .add_filter(ReplayFilterKind::TemporalRange)
            .expect("replay analysis test fixture");
        panel
            .controller
            .add_filter(ReplayFilterKind::Polarity)
            .expect("replay analysis test fixture");
        panel.filter_drawer = FilterDrawerState::Open;
        panel.selected_filter = Some(0);
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let target = window_cx
        .debug_bounds("replay-filter-select-0")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        target.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        target.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.selected_filter, Some(0))
    });
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::MoveFilterDown(0), cx);
    });
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(
            panel
                .controller
                .draft_filters()
                .expect("replay analysis test fixture")
                .kind_order(),
            vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
        );
        assert_eq!(panel.selected_filter, Some(1));
        assert_eq!(
            panel.editing_filter().map(|field| field.index),
            None,
            "reordering clears a half-finished field edit"
        );
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(
        window_cx
            .debug_bounds("replay-filter-parameter-1-start-us")
            .is_some(),
        "the editor follows the reordered filter"
    );
}

#[gpui::test]
async fn rerun_preflight_explains_a_missing_source_before_the_action(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    let missing =
        std::env::temp_dir().join(format!("pcap-n51-36-7-missing-{}.mcap", std::process::id()));
    remove_fixture_file(&missing);
    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                replay_session_active: true,
                source_generation: Some(1),
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
                ..Default::default()
            },
            cx,
        );
        panel.set_native_source_path(Some(missing.clone()), cx);
        assert!(!panel.native_job_enabled());
        let reason = panel
            .rerun_unavailable_reason()
            .expect("replay analysis test fixture");
        assert!(reason.contains("missing"), "{reason}");
        assert_eq!(panel.rerun_unavailable_short_reason(), Some("check source"));
    });
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());
}

#[gpui::test]
async fn mounted_compact_replay_workspace_collapses_filters_but_keeps_open_in_rerun(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let actions = window_cx
        .debug_bounds("replay-compact-actions")
        .expect("replay analysis test fixture");
    assert!(
        actions.bottom() <= px(272.),
        "the compact workspace must leave room for the event image: {actions:?}"
    );
    for id in [
        "replay-compact-actions",
        "replay-native-analysis",
        "replay-filter-drawer-toggle",
        "replay-secondary-tools-toggle",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "{id} must stay visible in the compact workspace"
        );
    }
    assert!(window_cx.debug_bounds("replay-filter-rail").is_none());
    assert!(window_cx.debug_bounds("replay-filter-apply").is_none());
    panel.update(window_cx, |panel, cx| {
        panel.activate(PanelAction::ToggleFilterDrawer, cx);
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(panel.read_with(window_cx, |panel, _| panel.filter_drawer.is_open()));
    assert!(window_cx.debug_bounds("replay-filter-rail").is_some());
    assert!(window_cx.debug_bounds("replay-filter-apply").is_some());
}

#[gpui::test]
async fn mounted_open_in_rerun_is_visible_and_states_why_it_is_unavailable(
    cx: &mut TestAppContext,
) {
    let source = temporary_mcap("rerun-reason");
    let (viewer_root, viewer_app) = fake_rerun_application("rerun-reason");
    let (panel, window_cx) = cx.add_window_view(move |_, cx| {
        ReplayAnalysisPanel::new_with_rerun_application(cx, viewer_app)
    });
    window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-native-analysis").is_some());
    assert!(window_cx.debug_bounds("replay-rerun-link").is_some());
    assert!(
        window_cx
            .debug_bounds("replay-rerun-details-toggle")
            .is_some()
    );
    assert_eq!(
        panel
            .read_with(window_cx, |panel, _| panel.rerun_unavailable_reason())
            .as_deref(),
        Some("Open a validated replay recording to inspect it in Rerun.")
    );
    assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());

    panel.update(window_cx, |panel, cx| {
        panel.set_native_source_path(Some(source.clone()), cx);
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                replay_session_active: true,
                source_generation: Some(1),
                export_directory: PathBuf::from("/exports"),
                recording_active: true,
                ..Default::default()
            },
            cx,
        );
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert_eq!(
        panel
            .read_with(window_cx, |panel, _| panel.rerun_unavailable_reason())
            .as_deref(),
        Some("Stop recording before opening Rerun.")
    );
    assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());

    panel.update(window_cx, |panel, cx| {
        panel.set_host_context(
            ReplayHostContext {
                source: Source::Replay,
                replay_session_active: true,
                source_generation: Some(1),
                export_directory: PathBuf::from("/exports"),
                recording_active: false,
                ..Default::default()
            },
            cx,
        );
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    panel.read_with(window_cx, |panel, _| {
        assert_eq!(panel.rerun_unavailable_reason(), None);
        assert!(panel.native_job_enabled());
        assert!(panel.rerun_hint_text().is_some());
    });
    assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_none());
    remove_fixture_file(&source);
    remove_fixture_dir(&viewer_root);
}

#[test]
fn non_responsive_request_times_out_and_releases_playback_filter_and_export_controls() {
    let mut controller = controller();
    let request_id = controller
        .request_seek(220)
        .expect("replay analysis test fixture");
    let request = dispatched_request(&mut controller);
    assert_eq!(request.request_id, request_id);
    assert!(!controller.can_edit_filters());
    assert!(controller.pending_request().is_some());
    assert_eq!(
        controller.request_playback(true),
        Err(ReplayControllerError::RequestPending)
    );

    let deadline = controller
        .request_deadline()
        .expect("replay analysis test fixture");
    assert!(!controller.expire_request_at(deadline - Duration::from_millis(1)));
    assert!(controller.pending_request().is_some());
    assert!(controller.expire_request_at(deadline));

    assert!(controller.pending_request().is_none());
    assert!(controller.can_edit_filters());
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("abandoned")
    );
    assert!(matches!(
        controller.request,
        ReplayRequestState::TimedOut { .. }
    ));
    let (timed_out, message) = controller
        .request
        .terminal()
        .expect("replay analysis test fixture");
    assert_eq!(timed_out.request_id, request_id);
    assert!(message.contains("abandoned"));
    assert!(!controller.receive_result(ReplayAnalysisResult {
        generation: request.generation,
        request_id,
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot: snapshot(),
            temporal_state_reset: true,
        },
    }));

    let retry = controller
        .request_playback(true)
        .expect("replay analysis test fixture");
    let retried = dispatched_request(&mut controller);
    assert_eq!(retried.request_id, retry);
    assert!(matches!(
        controller.request,
        ReplayRequestState::Awaiting(_)
    ));
}

#[test]
fn request_taken_without_a_dispatcher_times_out_instead_of_blocking_forever() {
    let mut controller = controller();
    let request_id = controller
        .request_seek(150)
        .expect("replay analysis test fixture");
    let now = Instant::now();
    let taken = controller.take_requests_at(now);
    assert_eq!(taken.len(), 1);
    assert_eq!(first_request(&taken).request_id, request_id);
    assert!(controller.pending_request().is_some());
    assert!(!controller.can_edit_filters());
    assert!(
        !controller.expire_request_at(now + REQUEST_DISPATCH_DEADLINE - Duration::from_millis(1))
    );
    assert!(controller.expire_request_at(now + REQUEST_DISPATCH_DEADLINE));

    assert!(controller.pending_request().is_none());
    assert!(controller.can_edit_filters());
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("abandoned")
    );
    controller
        .request_playback(false)
        .expect("request playback accepted");
}

#[test]
fn dispatcher_start_failure_is_a_visible_failed_request_with_immediate_retry() {
    let mut controller = controller();
    let request_id = controller
        .request_seek(220)
        .expect("replay analysis test fixture");
    let request = controller
        .take_requests()
        .pop()
        .expect("replay analysis test fixture");
    assert!(controller.reject_queued_request(
        request.generation,
        request_id,
        "worker pipe unavailable".into(),
    ));

    assert!(controller.pending_request().is_none());
    assert!(controller.can_edit_filters());
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("not delivered")
    );
    assert!(matches!(
        controller.request,
        ReplayRequestState::Failed { .. }
    ));
    let (failed, message) = controller
        .request
        .terminal()
        .expect("replay analysis test fixture");
    assert_eq!(failed.request_id, request_id);
    assert!(message.contains("not delivered"));
    controller
        .request_playback(false)
        .expect("request playback accepted");
}

#[test]
fn terminal_host_change_clears_an_awaiting_export_cancel_and_allows_a_fresh_session() {
    let mut controller = controller();
    let mut selected = snapshot();
    selected.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    controller
        .accept_timeline(ReplaySessionGeneration(3), selected)
        .expect("replay analysis test fixture");
    controller
        .request_export_clip(ClipExportMode::OriginalEvents)
        .expect("replay analysis test fixture");
    dispatched_request(&mut controller);
    controller
        .request_cancel_export()
        .expect("replay analysis test fixture");
    assert!(controller.export_cancel_requested());
    assert_eq!(controller.take_export_cancel_requests().len(), 1);
    assert!(controller.export_cancel_requested());

    controller.set_host_context(ReplayHostContext {
        source: Source::Camera,
        live_session_active: true,
        live_recording_active: false,
        replay_session_active: false,
        source_generation: None,
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });

    assert!(controller.pending_request().is_none());
    assert!(!controller.export_cancel_requested());
    assert!(controller.export_progress().is_none());
    assert!(controller.last_message().is_none());
    assert!(matches!(controller.request, ReplayRequestState::Idle));
    assert!(controller.snapshot().is_none());
    assert_eq!(controller.gate(), ReplayTransportGate::ReplayOnly);

    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: false,
        replay_session_active: true,
        source_generation: Some(2),
        replay_analysis_error: None,
        replay_completed: false,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    assert!(
        controller
            .accept_timeline_for_source(2, ReplaySessionGeneration(5), snapshot())
            .expect("replay analysis test fixture")
    );
    controller
        .request_playback(true)
        .expect("request playback accepted");
}

#[test]
fn unacknowledged_export_cancel_times_out_and_allows_a_retry() {
    let mut controller = controller();
    let mut selected = snapshot();
    selected.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(130, 190).expect("replay analysis test fixture"),
    );
    controller
        .accept_timeline(ReplaySessionGeneration(3), selected)
        .expect("replay analysis test fixture");
    controller
        .request_export_clip(ClipExportMode::OriginalEvents)
        .expect("replay analysis test fixture");
    dispatched_request(&mut controller);
    controller
        .request_cancel_export()
        .expect("replay analysis test fixture");

    let now = Instant::now();
    assert_eq!(controller.take_export_cancel_requests_at(now).len(), 1);
    assert!(controller.export_cancel_requested());
    assert_eq!(
        controller.request_deadline(),
        Some(now + REQUEST_CANCEL_DEADLINE)
    );
    assert!(
        !controller.expire_request_at(now + REQUEST_CANCEL_DEADLINE - Duration::from_millis(1))
    );
    assert!(controller.expire_request_at(now + REQUEST_CANCEL_DEADLINE));

    assert!(!controller.export_cancel_requested());
    assert!(controller.can_cancel_export());
    assert!(
        controller
            .last_message()
            .expect("replay analysis test fixture")
            .contains("not acknowledged")
    );
    controller
        .request_cancel_export()
        .expect("replay analysis test fixture");
    assert!(controller.export_cancel_requested());
}

#[test]
fn replay_timecode_parser_accepts_clock_and_bare_seconds() {
    let short = SensorTimeBounds::new(100, 200_100).expect("replay analysis test fixture");
    assert_eq!(parse_replay_timecode("0", short), Ok(100));
    assert_eq!(parse_replay_timecode("0.100", short), Ok(100_100));
    assert_eq!(parse_replay_timecode("00:00.150", short), Ok(150_100));
    assert_eq!(parse_replay_timecode("00:00.200", short), Ok(200_100));
    assert_eq!(parse_replay_timecode(" 00:00.001 ", short), Ok(1_100));
    let long = SensorTimeBounds::new(0, 4_000_000_000).expect("replay analysis test fixture");
    assert_eq!(parse_replay_timecode("1:02.5", long), Ok(62_500_000));
    assert_eq!(
        parse_replay_timecode("01:02:03.004", long),
        Ok(3_723_004_000)
    );
    assert_eq!(parse_replay_timecode("90", long), Ok(90_000_000));
    assert_eq!(parse_replay_timecode("0.000001", long), Ok(1));
}

#[test]
fn replay_timecode_parser_rejects_malformed_negative_and_out_of_range() {
    let bounds = SensorTimeBounds::new(100, 300).expect("replay analysis test fixture");
    assert_eq!(
        parse_replay_timecode("", bounds),
        Err(TimecodeParseError::Empty)
    );
    assert_eq!(
        parse_replay_timecode("   ", bounds),
        Err(TimecodeParseError::Empty)
    );
    assert_eq!(
        parse_replay_timecode("-0.5", bounds),
        Err(TimecodeParseError::Negative)
    );
    for malformed in ["abc", "1:2:3:4", "1::2", "1.", ".5", "1.2.3", "1e3", "+1"] {
        assert_eq!(
            parse_replay_timecode(malformed, bounds),
            Err(TimecodeParseError::Malformed),
            "{malformed}"
        );
    }
    assert_eq!(
        parse_replay_timecode("1.1234567", bounds),
        Err(TimecodeParseError::FractionPrecision)
    );
    assert_eq!(
        parse_replay_timecode("1:60", bounds),
        Err(TimecodeParseError::ComponentRange)
    );
    assert_eq!(
        parse_replay_timecode("00:61.000", bounds),
        Err(TimecodeParseError::ComponentRange)
    );
    assert_eq!(
        parse_replay_timecode("00:00.201", bounds),
        Err(TimecodeParseError::OutOfRange)
    );
    assert_eq!(
        parse_replay_timecode("200.001", bounds),
        Err(TimecodeParseError::OutOfRange)
    );
}

#[test]
fn trackpad_scroll_converts_axes_and_clamps_to_the_recording() {
    let bounds = SensorTimeBounds::new(1_000, 2_000).expect("replay analysis test fixture");
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: 50.0, y: 0.0 },
            500.0,
            bounds,
            1_500
        ),
        Some(1_600)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: -50.0, y: 0.0 },
            500.0,
            bounds,
            1_500
        ),
        Some(1_400)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: 0.0, y: 50.0 },
            500.0,
            bounds,
            1_500
        ),
        Some(1_400)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: 0.0, y: -50.0 },
            500.0,
            bounds,
            1_500
        ),
        Some(1_600)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Lines { x: 1.0, y: 0.0 },
            480.0,
            bounds,
            1_500
        ),
        Some(1_550)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels {
                x: 100_000.0,
                y: 0.0
            },
            500.0,
            bounds,
            1_900
        ),
        Some(2_000)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels {
                x: -100_000.0,
                y: 0.0
            },
            500.0,
            bounds,
            1_100
        ),
        Some(1_000)
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: 0.0, y: 0.0 },
            500.0,
            bounds,
            1_500
        ),
        None
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels {
                x: f32::NAN,
                y: 0.0
            },
            500.0,
            bounds,
            1_500
        ),
        None
    );
    assert_eq!(
        scroll_scrub_target_us(
            ScrubScrollDelta::Pixels { x: 1.0, y: 0.0 },
            0.0,
            bounds,
            1_500
        ),
        None
    );
}

#[test]
fn scroll_seek_coalescer_keeps_only_the_latest_target_until_settlement() {
    let mut coalescer = ScrollSeekCoalescer::default();
    assert_eq!(coalescer.base_target_us(500), 500);
    coalescer.retain(600);
    assert_eq!(coalescer.base_target_us(500), 600);
    assert_eq!(coalescer.dispatch_ready(false, 500), Some(600));
    coalescer.mark_dispatched(600);
    assert_eq!(coalescer.base_target_us(500), 600);
    coalescer.retain(700);
    coalescer.retain(800);
    assert_eq!(coalescer.base_target_us(500), 800);
    assert_eq!(coalescer.dispatch_ready(false, 500), None);
    coalescer.settle();
    assert_eq!(coalescer.dispatch_ready(false, 600), Some(800));
    coalescer.mark_dispatched(800);
    coalescer.settle();
    assert_eq!(coalescer.dispatch_ready(false, 800), None);

    let mut retry = ScrollSeekCoalescer::default();
    retry.retain(300);
    let target = retry
        .dispatch_ready(false, 200)
        .expect("replay analysis test fixture");
    retry.requeue(target);
    assert_eq!(retry.dispatch_ready(false, 200), Some(300));
}

#[gpui::test]
async fn play_again_after_the_displayed_cursor_reaches_the_end_requests_restart(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        let mut controller = playing_controller(MAX_PLAYBACK_RATE);
        controller.reset_playback_cursor_at(Instant::now() - Duration::from_secs(1));
        panel.controller = controller;
        cx.notify();
    });
    panel.update(window_cx, |panel, cx| {
        assert_eq!(
            panel.controller.playback_intent_at(Instant::now()),
            Some(PlaybackIntent::PlayAgain)
        );
        panel.activate(PanelAction::TogglePlayback, cx);
    });
    panel.update(window_cx, |panel, _| {
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(
            &first_request(&requests).operation,
            ReplayOperation::SetPlayback { playing: true }
        ));
    });
}

#[gpui::test]
async fn mounted_timecode_edit_submits_a_seek_and_keeps_the_duration_visible(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        let timeline = &mut panel
            .controller
            .connected
            .as_mut()
            .expect("replay analysis test fixture")
            .1
            .timeline;
        timeline.sensor_time_range =
            SensorTimeBounds::new(1_000_000, 3_000_000).expect("replay analysis test fixture");
        timeline.cursor_us = 1_500_000;
        timeline.previous_step_target_us = Some(1_400_000);
        timeline.next_step_target_us = Some(1_600_000);
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let bounds = window_cx
        .debug_bounds("replay-current-time")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    panel.read_with(window_cx, |panel, cx| {
        let session = panel.time_edit_session().expect("time editor opens");
        assert_eq!(
            session.input.read(cx).text(),
            "00:00.500000",
            "the editor starts from the live cursor"
        );
    });
    assert!(window_cx.debug_bounds("replay-time-edit").is_some());
    assert!(window_cx.debug_bounds("replay-current-time").is_none());
    assert!(window_cx.debug_bounds("replay-duration").is_some());
    panel.update(window_cx, |panel, cx| {
        let input = panel
            .time_edit_session()
            .expect("replay analysis test fixture")
            .input
            .clone();
        input.update(cx, |input, cx| input.set_text("00:01.250", cx));
    });
    window_cx.simulate_keystrokes("enter");
    window_cx.run_until_parked();
    panel.update(window_cx, |panel, _| {
        assert!(panel.time_edit_session().is_none());
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            first_request(&requests).operation,
            ReplayOperation::Seek {
                sensor_time_us: 2_250_000,
                reset_temporal_state: true,
            }
        );
    });
}

#[gpui::test]
async fn mounted_timecode_edit_rejects_invalid_values_and_cancels_without_seeking(
    cx: &mut TestAppContext,
) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        let timeline = &mut panel
            .controller
            .connected
            .as_mut()
            .expect("replay analysis test fixture")
            .1
            .timeline;
        timeline.sensor_time_range =
            SensorTimeBounds::new(1_000_000, 3_000_000).expect("replay analysis test fixture");
        timeline.cursor_us = 1_500_000;
        timeline.previous_step_target_us = Some(1_400_000);
        timeline.next_step_target_us = Some(1_600_000);
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let bounds = window_cx
        .debug_bounds("replay-current-time")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        bounds.center(),
        MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    panel.update(window_cx, |panel, cx| {
        let input = panel
            .time_edit_session()
            .expect("replay analysis test fixture")
            .input
            .clone();
        input.update(cx, |input, cx| input.set_text("bogus", cx));
    });
    window_cx.simulate_keystrokes("enter");
    window_cx.run_until_parked();
    panel.update(window_cx, |panel, _| {
        let session = panel
            .time_edit_session()
            .expect("invalid time stays editable");
        assert!(
            session
                .error
                .as_deref()
                .is_some_and(|error| error.contains("[[HH:]MM:]SS"))
        );
        assert!(panel.controller.pending_request().is_none());
    });
    panel.update(window_cx, |panel, cx| {
        let input = panel
            .time_edit_session()
            .expect("replay analysis test fixture")
            .input
            .clone();
        input.update(cx, |input, cx| input.set_text("00:02.001", cx));
    });
    window_cx.simulate_keystrokes("enter");
    window_cx.run_until_parked();
    panel.update(window_cx, |panel, _| {
        let session = panel
            .time_edit_session()
            .expect("out-of-range time stays editable");
        assert_eq!(
            session.error.as_deref(),
            Some("Choose a time inside this recording.")
        );
        assert!(panel.controller.pending_request().is_none());
    });
    window_cx.simulate_keystrokes("escape");
    window_cx.run_until_parked();
    panel.update(window_cx, |panel, _| {
        assert!(panel.time_edit_session().is_none());
        assert!(panel.controller.take_requests().is_empty());
    });
}

#[gpui::test]
async fn mounted_timeline_scroll_coalesces_to_the_latest_target(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    let track = window_cx
        .debug_bounds("replay-timeline-scrubber")
        .expect("replay analysis test fixture");
    window_cx.simulate_mouse_move(track.center(), None, gpui::Modifiers::default());
    window_cx.simulate_event(ScrollEvent {
        position: track.center(),
        delta: ScrollDelta::Pixels(gpui::point(px(50.), px(0.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    window_cx.run_until_parked();
    let first = panel.update(window_cx, |panel, _| {
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        requests
            .into_iter()
            .next()
            .expect("replay analysis test fixture")
    });
    let first_target = match first.operation {
        ReplayOperation::Seek { sensor_time_us, .. } => Some(sensor_time_us),
        _ => None,
    }
    .expect("trackpad scrolling must request a seek");
    assert!(
        (200..=300).contains(&first_target),
        "scroll delta stays inside the recording: {first_target}"
    );
    panel.update(window_cx, |panel, cx| {
        assert!(
            panel
                .controller
                .mark_dispatched(first.generation, first.request_id)
        );
        panel.scroll_seek.retain(280);
        panel.scroll_seek.retain(300);
        panel.scrub_by_scroll(
            &ScrollEvent {
                position: track.center(),
                delta: ScrollDelta::Pixels(gpui::point(px(0.), px(0.))),
                modifiers: Default::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            },
            cx,
        );
        assert!(panel.controller.take_requests().is_empty());
    });
    panel.update(window_cx, |panel, cx| {
        let mut applied = snapshot();
        applied.timeline.cursor_us = first_target;
        applied.timeline.previous_step_target_us = (first_target > 100).then_some(first_target - 1);
        applied.timeline.next_step_target_us = (first_target < 300).then_some(first_target + 1);
        assert!(panel.receive_result(
            ReplayAnalysisResult {
                generation: first.generation,
                request_id: first.request_id,
                outcome: ReplayAnalysisOutcome::Applied {
                    snapshot: applied,
                    temporal_state_reset: true,
                },
            },
            cx,
        ));
        let requests = panel.controller.take_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            first_request(&requests).operation,
            ReplayOperation::Seek {
                sensor_time_us: 300,
                reset_temporal_state: true,
            }
        );
    });
}

#[gpui::test]
async fn timed_out_request_surfaces_a_visible_retry_message_in_the_panel(cx: &mut TestAppContext) {
    let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
    panel.update(window_cx, |panel, cx| {
        panel.controller = controller();
        panel
            .controller
            .request_seek(220)
            .expect("replay analysis test fixture");
        let request = panel
            .take_requests()
            .pop()
            .expect("replay analysis test fixture");
        assert!(
            panel
                .controller
                .mark_dispatched(request.generation, request.request_id)
        );
        let deadline = panel
            .controller
            .request_deadline()
            .expect("replay analysis test fixture");
        assert!(panel.expire_request_at(deadline, cx));
    });
    panel.read_with(window_cx, |panel, _| {
        assert!(panel.controller.pending_request().is_none());
        assert!(panel.controller.can_edit_filters());
        let status = panel.gate_text();
        assert!(status.contains("abandoned"), "{status}");
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("replay-status").is_some());
}

#[test]
fn looping_cursor_wraps_within_selected_range_and_reanchors_on_frame_wrap() {
    let mut controller = playing_controller(1.0);
    let mut looping = snapshot();
    looping.timeline.playing = true;
    looping.timeline.playback_loop = true;
    looping.timeline.cursor_us = 150;
    looping.timeline.previous_step_target_us = Some(140);
    looping.timeline.next_step_target_us = Some(160);
    looping.timeline.playback = PlaybackSelection::Committed(
        SensorTimeRange::new(150, 200).expect("replay analysis test fixture"),
    );
    assert!(
        controller
            .accept_timeline(ReplaySessionGeneration(4), looping)
            .expect("replay analysis test fixture")
    );
    let anchor = Instant::now();
    controller.reset_playback_cursor_at(anchor);
    assert_eq!(
        controller.displayed_cursor_us_at(anchor + Duration::from_micros(25)),
        Some(175)
    );
    assert_eq!(
        controller.displayed_cursor_us_at(anchor + Duration::from_micros(60)),
        Some(160)
    );
    assert!(controller.cursor_animation_active_at(anchor + Duration::from_secs(5)));
    assert_eq!(
        controller.playback_intent_at(anchor + Duration::from_secs(5)),
        Some(PlaybackIntent::Pause)
    );

    assert!(controller.preview_frame_painted(1, 195));
    assert!(controller.preview_frame_painted(2, 152));
    assert_eq!(
        controller
            .playback_cursor_clock
            .expect("replay analysis test fixture")
            .anchor_sensor_time_us,
        152
    );
}

#[test]
fn playback_loop_toggle_queues_behind_an_inflight_range_request() {
    let mut controller = playing_controller(1.0);
    let range = SensorTimeRange::new(120, 180).expect("replay analysis test fixture");
    let range_id = controller
        .request_set_range(range)
        .expect("replay analysis test fixture");
    let range_request = dispatched_request(&mut controller);
    assert_eq!(range_request.request_id, range_id);

    assert_eq!(controller.request_set_playback_loop(true), Ok(None));
    assert_eq!(controller.effective_playback_loop(), Some(true));
    assert!(controller.take_requests().is_empty());

    let mut after_range = snapshot();
    after_range.timeline.playing = true;
    after_range.timeline.cursor_us = 120;
    after_range.timeline.previous_step_target_us = Some(110);
    after_range.timeline.next_step_target_us = Some(130);
    after_range.timeline.playback = PlaybackSelection::Committed(range);
    assert!(applied(&mut controller, &range_request, after_range));

    let loop_request = dispatched_request(&mut controller);
    assert_eq!(
        loop_request.operation,
        ReplayOperation::SetPlaybackLoop { enabled: true }
    );
    let mut after_loop = snapshot();
    after_loop.timeline.playing = true;
    after_loop.timeline.playback_loop = true;
    after_loop.timeline.cursor_us = 120;
    after_loop.timeline.previous_step_target_us = Some(110);
    after_loop.timeline.next_step_target_us = Some(130);
    after_loop.timeline.playback = PlaybackSelection::Committed(range);
    assert!(applied(&mut controller, &loop_request, after_loop));
    assert_eq!(controller.effective_playback_loop(), Some(true));
}

#[test]
fn range_drag_move_clamps_to_nonzero_recording_start() {
    let bounds =
        SensorTimeBounds::new(772_168_002, 782_143_998).expect("replay analysis test fixture");
    let original =
        SensorTimeRange::new(773_000_000, 775_000_000).expect("replay analysis test fixture");
    let mut moved = RangeDrag::new(RangeDragMode::Move, 774_000_000, Some(original))
        .expect("replay analysis test fixture");
    moved.selection.update(772_168_002);
    let range = moved.range(bounds).expect("clamped range");
    assert_eq!(range.start_us, bounds.start_us);
    assert!(bounds.includes(range));
    assert!(RangeDrag::new(RangeDragMode::Move, 774_000_000, None).is_none());
    assert!(RangeDrag::new(RangeDragMode::MoveIn, 774_000_000, None).is_none());
    assert!(RangeDrag::new(RangeDragMode::MoveOut, 774_000_000, None).is_none());
}

#[derive(Clone, Debug)]
struct FixedClock(std::rc::Rc<std::cell::Cell<Instant>>);

impl ReplayClock for FixedClock {
    fn now(&self) -> Instant {
        self.0.get()
    }
}

#[test]
fn injected_clock_drives_implicit_transition_deadlines() {
    let start = Instant::now();
    let clock = std::rc::Rc::new(std::cell::Cell::new(start));
    let mut controller = ReplayAnalysisController::with_clock(FixedClock(clock.clone()));
    controller.set_host_context(ReplayHostContext {
        source: Source::Replay,
        replay_session_active: true,
        source_generation: Some(1),
        export_directory: PathBuf::from("/exports"),
        ..Default::default()
    });
    controller
        .accept_timeline(ReplaySessionGeneration(1), snapshot())
        .expect("replay analysis test fixture");
    let request_id = controller
        .request_playback(true)
        .expect("replay analysis test fixture");
    assert_eq!(
        controller.request_deadline(),
        Some(start + REQUEST_DISPATCH_DEADLINE)
    );
    clock.set(start + Duration::from_secs(1));
    let requests = controller.take_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(first_request(&requests).request_id, request_id);
    assert_eq!(
        controller.request_deadline(),
        Some(start + Duration::from_secs(1) + REQUEST_DISPATCH_DEADLINE)
    );
}

#[test]
fn panel_section_plan_and_timeline_cursor_are_pure_views() {
    let open_standalone = PanelSectionPlan::new(
        ReplaySectionLayout::Standalone,
        900.0,
        FilterDrawerState::Open,
        Disclosure::Collapsed,
    );
    assert!(open_standalone.standalone);
    assert!(!open_standalone.compact_workspace);
    assert!(open_standalone.filter_drawer_visible);
    assert!(!open_standalone.show_filter_toggle);
    assert!(!open_standalone.secondary_tools_visible);
    assert!(open_standalone.show_rerun_actions);
    assert!(!open_standalone.show_compact_actions);

    let compact = PanelSectionPlan::new(
        ReplaySectionLayout::Standalone,
        480.0,
        FilterDrawerState::Closed,
        Disclosure::Expanded,
    );
    assert!(compact.compact_workspace);
    assert!(!compact.filter_drawer_visible);
    assert!(!compact.show_filter_toggle);
    assert!(compact.secondary_tools_visible);
    assert!(compact.show_compact_actions);
    assert!(!compact.show_rerun_actions);

    let preview = PanelSectionPlan::new(
        ReplaySectionLayout::Preview,
        480.0,
        FilterDrawerState::Closed,
        Disclosure::Collapsed,
    );
    assert!(preview.preview);
    assert!(!preview.standalone);
    assert!(preview.secondary_tools_visible);
    assert!(preview.show_rerun_actions);

    let snapshot = snapshot();
    let cursor = TimelineCursorView::new(Some(&snapshot), Some(250), None, None);
    assert_eq!(cursor.cursor_us, Some(250));
    assert_eq!(
        cursor.cursor_marker,
        Some(snapshot.timeline.sensor_time_range.fraction_at(250) as f32)
    );
    assert_eq!(cursor.position_us, Some(150));
    assert_eq!(cursor.duration_us, Some(200));
    assert_eq!(cursor.selection_marker, None);
    let empty = TimelineCursorView::new(None, Some(250), None, None);
    assert_eq!(empty.cursor_us, None);
    assert_eq!(empty.cursor_marker, None);
    assert_eq!(empty.position_us, None);
}
