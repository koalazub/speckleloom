use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::*;
use crate::playback_shortcuts::{PLAYBACK_ACTIONS, PlaybackAction};
use crate::replay_analysis::{
    ClipExportMode, ClipExportProgress, DEFAULT_PLAYBACK_RATE, FilterParameter, PlaybackSelection,
    ReplayAnalysisOutcome, ReplayAnalysisProgressEvent, ReplayAnalysisRequest,
    ReplayAnalysisResult, ReplayFilterChain, ReplayFilterField, ReplayFilterKind, ReplayFilterSpec,
    ReplayOperation, ReplayRate, ReplayRequestId, ReplaySessionGeneration,
    ReplayTimelineDescriptor, SensorGeometry,
};
use crate::rune_app::state::AppState;

const GENERATION: ReplaySessionGeneration = ReplaySessionGeneration(3);
const SOURCE_GENERATION: u64 = 1;
const END_US: u64 = 2_000_000;
const BASE_CURSOR_US: u64 = 1_000_000;

fn snapshot_base() -> Result<ReplayAnalysisSnapshot, String> {
    Ok(ReplayAnalysisSnapshot {
        timeline: ReplayTimelineDescriptor {
            source_path: PathBuf::from("/recordings/source.mcap"),
            sensor_time_range: SensorTimeBounds::new(0, END_US).map_err(|e| e.to_string())?,
            cursor_us: BASE_CURSOR_US,
            playing: false,
            playback_loop: false,
            playback: PlaybackSelection::Empty,
            previous_step_target_us: Some(BASE_CURSOR_US - 1_000),
            next_step_target_us: Some(BASE_CURSOR_US + 1_000),
            geometry: SensorGeometry::new(1280, 720).map_err(|e| e.to_string())?,
            rate: DEFAULT_PLAYBACK_RATE,
            activity_on: vec![1, 2, 0],
            activity_off: vec![0, 3, 1],
        },
        filters: ReplayFilterChain::empty(),
        filters_bypassed: false,
        filter_counts: None,
    })
}

fn snapshot_at(cursor_us: u64) -> Result<ReplayAnalysisSnapshot, String> {
    let mut snapshot = snapshot_base()?;
    snapshot.timeline.cursor_us = cursor_us;
    snapshot.timeline.previous_step_target_us =
        (cursor_us > 0).then_some(cursor_us.saturating_sub(1_000));
    snapshot.timeline.next_step_target_us =
        (cursor_us < END_US).then_some((cursor_us + 1_000).min(END_US));
    Ok(snapshot)
}

fn app_with_replay(replay: ReplayState) -> AppState {
    let mut app = AppState::default();
    app.replay = replay;
    app
}

fn ready_state() -> Result<ReplayState, String> {
    let mut state = ReplayState::default();
    state.set_host_context(ReplayHostContext {
        source: Source::Replay,
        live_session_active: false,
        live_recording_active: false,
        replay_session_active: true,
        replay_completed: false,
        source_generation: Some(SOURCE_GENERATION),
        replay_analysis_error: None,
        export_directory: PathBuf::from("/exports"),
        recording_active: false,
    });
    let accepted = state
        .intake_timeline_snapshot(GENERATION, snapshot_base()?)
        .map_err(|e| e.to_string())?;
    if !accepted {
        return Err("timeline snapshot was not accepted".into());
    }
    Ok(state)
}

fn take_one(state: &mut ReplayState) -> Result<ReplayAnalysisRequest, String> {
    let mut requests = state.take_outbound_requests().into_iter();
    let request = requests
        .next()
        .ok_or_else(|| "expected one outbound request".to_owned())?;
    if requests.next().is_some() {
        return Err("expected exactly one outbound request".into());
    }
    Ok(request)
}

fn dispatch_one(state: &mut ReplayState) -> Result<ReplayAnalysisRequest, String> {
    let request = take_one(state)?;
    if !state.mark_dispatched(request.generation, request.request_id) {
        return Err("request was not marked dispatched".into());
    }
    Ok(request)
}

fn applied_result(
    request: &ReplayAnalysisRequest,
    snapshot: ReplayAnalysisSnapshot,
    temporal_state_reset: bool,
) -> ReplayAnalysisResult {
    ReplayAnalysisResult {
        generation: request.generation,
        request_id: request.request_id,
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot,
            temporal_state_reset,
        },
    }
}

fn key_event(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn boxed(message: String) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message))
}

#[test]
fn timecode_parse_and_format_preserve_bounds_and_uint64_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let bounds = SensorTimeBounds::new(100, 100_000_100)?;
    assert_eq!(
        parse_replay_timecode(" 00:01.250 ", bounds)?,
        100 + 1_250_000
    );
    assert_eq!(parse_replay_timecode("12.5", bounds)?, 100 + 12_500_000);
    assert_eq!(
        parse_replay_timecode("1:02.000003", bounds)?,
        100 + 62_000_003
    );
    assert_eq!(parse_replay_timecode("00:00:02", bounds)?, 100 + 2_000_000);
    assert_eq!(
        parse_replay_timecode("", bounds),
        Err(TimecodeParseError::Empty)
    );
    assert_eq!(
        parse_replay_timecode("-1", bounds),
        Err(TimecodeParseError::Negative)
    );
    assert_eq!(
        parse_replay_timecode("+1", bounds),
        Err(TimecodeParseError::Malformed)
    );
    assert_eq!(
        parse_replay_timecode("not-a-time", bounds),
        Err(TimecodeParseError::Malformed)
    );
    assert_eq!(
        parse_replay_timecode("1.1234567", bounds),
        Err(TimecodeParseError::FractionPrecision)
    );
    assert_eq!(
        parse_replay_timecode("60:00", bounds),
        Err(TimecodeParseError::ComponentRange)
    );
    assert_eq!(
        parse_replay_timecode("1:60", bounds),
        Err(TimecodeParseError::ComponentRange)
    );
    assert_eq!(
        parse_replay_timecode("100.000001", bounds),
        Err(TimecodeParseError::OutOfRange)
    );
    assert_eq!(
        parse_replay_timecode("9999999999999999999999999999999999999999", bounds),
        Err(TimecodeParseError::OutOfRange)
    );
    let max_bounds = SensorTimeBounds::new(u64::MAX - 100, u64::MAX)?;
    assert_eq!(parse_replay_timecode("0.000100", max_bounds)?, u64::MAX);
    assert_eq!(
        parse_replay_timecode("0.000101", max_bounds),
        Err(TimecodeParseError::OutOfRange)
    );
    assert_eq!(format_editable_timecode(1_250_000), "00:01.250000");
    assert_eq!(format_editable_timecode(3_600_000_000), "01:00:00.000000");
    assert_eq!(format_relative_time(1_250_000), "00:01.250");
    assert_eq!(ReplayTimeUnit::Clock.format(1_250_000), "00:01.250");
    assert_eq!(ReplayTimeUnit::Seconds.format(1_250_000), "1.250000 s");
    assert_eq!(
        ReplayTimeUnit::Milliseconds.format(1_250_000),
        "1250.000 ms"
    );
    assert_eq!(ReplayTimeUnit::Microseconds.format(1_250_000), "1250000 µs");
    Ok(())
}

#[test]
fn playback_shortcut_mapping_covers_defaults_and_persisted_bindings()
-> Result<(), Box<dyn std::error::Error>> {
    let shortcuts = PlaybackShortcuts::default();
    for action in PLAYBACK_ACTIONS {
        assert!(!shortcuts.bindings(action).is_empty());
    }
    let plain = Mods::default();
    let shifted = Mods {
        shift: true,
        ..Mods::default()
    };
    let space = key_event(Key::Text(" ".to_owned()), plain);
    assert_eq!(
        action_for_key_event(&shortcuts, &space),
        Some(PlaybackAction::TogglePlayback)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("k".into()), plain)),
        Some(PlaybackAction::TogglePlayback)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Left, plain)),
        Some(PlaybackAction::SeekBackward)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Right, plain)),
        Some(PlaybackAction::SeekForward)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("j".into()), plain)),
        Some(PlaybackAction::SeekBackwardLong)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("l".into()), plain)),
        Some(PlaybackAction::SeekForwardLong)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text(",".into()), plain)),
        Some(PlaybackAction::StepBackward)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text(".".into()), plain)),
        Some(PlaybackAction::StepForward)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Home, plain)),
        Some(PlaybackAction::JumpStart)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::End, plain)),
        Some(PlaybackAction::JumpEnd)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("<".into()), plain)),
        Some(PlaybackAction::SpeedDown)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text(">".into()), plain)),
        Some(PlaybackAction::SpeedUp)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("<".into()), shifted)),
        Some(PlaybackAction::SpeedDown)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("l".into()), shifted)),
        Some(PlaybackAction::ToggleLoop)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("i".into()), plain)),
        Some(PlaybackAction::SetInPoint)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("o".into()), plain)),
        Some(PlaybackAction::SetOutPoint)
    );
    assert_eq!(
        action_for_key_event(&shortcuts, &key_event(Key::Text("o".into()), shifted)),
        Some(PlaybackAction::ClearRange)
    );
    let loaded = load_shortcut_pairs(&[
        ("shortcut.toggle_playback".into(), "shift-space".into()),
        ("shortcut.seek_backward".into(), "h".into()),
    ])?;
    assert_eq!(action_for_key_event(&loaded, &space), None);
    assert_eq!(
        action_for_key_event(&loaded, &key_event(Key::Text(" ".into()), shifted)),
        Some(PlaybackAction::TogglePlayback)
    );
    assert_eq!(
        action_for_key_event(&loaded, &key_event(Key::Text("h".into()), plain)),
        Some(PlaybackAction::SeekBackward)
    );
    let duplicate = load_shortcut_pairs(&[("shortcut.jump_start".into(), "j".into())]);
    let error = duplicate.err().ok_or("duplicate binding must fail")?;
    assert!(error.to_string().contains("assigned more than once"));
    assert!(std::error::Error::source(&error).is_some());
    Ok(())
}

#[test]
fn filter_chain_editing_parameter_validation_apply_reset_and_bypass()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.activate(ReplayPanelAction::AddFilter(
        ReplayFilterKind::TemporalRange,
    ));
    assert_eq!(
        state.draft_filters().map(|filters| filters.filters.len()),
        Some(1)
    );
    assert_eq!(state.selected_filter_index(), Some(0));
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("added to the draft chain"))
    );
    assert!(state.outbox_requests().is_empty());

    let start_field = ReplayFilterField {
        index: 0,
        parameter: FilterParameter::TemporalStart,
    };
    assert!(state.begin_filter_edit(start_field));
    assert_eq!(state.filter_edit_buffer(), Some("0"));
    state.set_filter_edit_text("1000");
    assert!(state.submit_filter_edit());
    assert!(state.editing_filter().is_none());
    let start = state
        .draft_filters()
        .and_then(|filters| filter_field_value(filters, start_field));
    assert_eq!(start, Some("1000".into()));

    let end_field = ReplayFilterField {
        index: 0,
        parameter: FilterParameter::TemporalEnd,
    };
    assert!(state.begin_filter_edit(end_field));
    state.set_filter_edit_text("bad");
    assert!(!state.submit_filter_edit());
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("must be an integer"))
    );
    state.set_filter_edit_text("500");
    assert!(state.cancel_filter_edit());
    let end = state
        .draft_filters()
        .and_then(|filters| filter_field_value(filters, end_field));
    assert_eq!(end, Some((END_US + 1).to_string()));

    state.activate(ReplayPanelAction::AddFilter(ReplayFilterKind::Polarity));
    state.activate(ReplayPanelAction::MoveFilterUp(1));
    let order = state
        .draft_filters()
        .map(ReplayFilterChain::kind_order)
        .ok_or("missing draft filters")?;
    assert_eq!(
        order,
        vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
    );
    state.activate(ReplayPanelAction::TogglePolarityOn(0));
    let polarity_toggled = matches!(
        state
            .draft_filters()
            .and_then(|filters| filters.filters.first()),
        Some(ReplayFilterSpec::Polarity(polarity)) if !polarity.include_on && polarity.include_off
    );
    assert!(polarity_toggled);
    state.activate(ReplayPanelAction::DisableFilter(1));
    assert_eq!(
        state.draft_filters().map(|filters| filters.filters.len()),
        Some(1)
    );
    assert_eq!(state.disabled_filters.len(), 1);
    state.activate(ReplayPanelAction::EnableFilter(0));
    assert_eq!(
        state.draft_filters().map(|filters| filters.filters.len()),
        Some(2)
    );
    assert!(state.disabled_filters.is_empty());
    state.activate(ReplayPanelAction::DisableFilter(0));
    assert_eq!(state.disabled_filters.len(), 1);
    state.activate(ReplayPanelAction::RemoveDisabledFilter(0));
    assert!(state.disabled_filters.is_empty());
    assert_eq!(
        state.draft_filters().map(|filters| filters.filters.len()),
        Some(1)
    );

    assert!(state.filters_dirty());
    assert!(state.filters_can_apply());
    let expected_filters = state
        .draft_filters()
        .cloned()
        .ok_or("missing draft filters")?;
    state.activate(ReplayPanelAction::ApplyFilters);
    let request = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        request.operation,
        ReplayOperation::SetFilters {
            filters: expected_filters.clone(),
            preserve_original_events: true,
            reset_temporal_state: true,
        }
    );
    let mut applied_snapshot = snapshot_base().map_err(boxed)?;
    applied_snapshot.filters = expected_filters;
    assert!(state.intake_result(applied_result(&request, applied_snapshot, true), None));
    assert!(!state.filters_dirty());
    assert_eq!(
        state.snapshot().map(|snapshot| snapshot.filters.clone()),
        Some(state.draft_filters().cloned().ok_or("missing draft")?)
    );

    state.activate(ReplayPanelAction::ToggleBypass);
    let bypass_request = take_one(&mut state).map_err(boxed)?;
    assert!(matches!(
        bypass_request.operation,
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: true,
            reset_temporal_state: true
        }
    ));
    assert!(state.mark_dispatched(bypass_request.generation, bypass_request.request_id));
    let mut bypassed_snapshot = state.snapshot().cloned().ok_or("missing snapshot")?;
    bypassed_snapshot.filters_bypassed = true;
    assert!(state.intake_result(
        applied_result(&bypass_request, bypassed_snapshot, true),
        None
    ));
    assert!(
        state
            .snapshot()
            .is_some_and(|snapshot| snapshot.filters_bypassed)
    );

    state.activate(ReplayPanelAction::ResetFilters);
    let reset_request = take_one(&mut state).map_err(boxed)?;
    assert!(matches!(
        reset_request.operation,
        ReplayOperation::ResetFilters {
            preserve_original_events: true,
            reset_temporal_state: true
        }
    ));
    assert!(state.mark_dispatched(reset_request.generation, reset_request.request_id));
    let mut reset_snapshot = state.snapshot().cloned().ok_or("missing snapshot")?;
    reset_snapshot.filters = ReplayFilterChain::empty();
    reset_snapshot.filters_bypassed = false;
    assert!(state.intake_result(applied_result(&reset_request, reset_snapshot, true), None));
    assert!(
        state
            .snapshot()
            .is_some_and(|snapshot| snapshot.filters.filters.is_empty())
    );
    Ok(())
}

#[test]
fn clip_export_modes_validate_progress_cancel_and_destination()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.activate(ReplayPanelAction::ExportClip);
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("Select both in and out points"))
    );
    assert!(state.outbox_requests().is_empty());

    let range = SensorTimeRange::new(200_000, 800_000)?;
    let select_request = state
        .request_select_range(range)
        .map_err(|error| error.to_string())?;
    let queued = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(queued.request_id, select_request);
    assert_eq!(queued.operation, ReplayOperation::SelectRange { range });
    let mut selected_snapshot = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    selected_snapshot.timeline.playback = PlaybackSelection::Committed(range);
    assert!(state.intake_result(applied_result(&queued, selected_snapshot, true), None));
    assert_eq!(state.selected_range(), Some(range));

    state.activate(ReplayPanelAction::SelectExportMode(
        ClipExportMode::OriginalEvents,
    ));
    assert!(state.export_enabled());
    state.activate(ReplayPanelAction::ExportClip);
    let export_request = take_one(&mut state).map_err(boxed)?;
    let (export_range, mode, output_path) = match &export_request.operation {
        ReplayOperation::ExportClip {
            range,
            mode,
            output_path,
            ..
        } => (*range, *mode, output_path.clone()),
        _ => return Err("expected ExportClip request".into()),
    };
    assert_eq!(export_range, range);
    assert_eq!(mode, ClipExportMode::OriginalEvents);
    assert_eq!(output_path.parent(), Some(std::path::Path::new("/exports")));
    assert_ne!(output_path, export_request.input_path);
    assert!(
        output_path
            .extension()
            .is_some_and(|extension| extension == "mcap")
    );
    let mut prepared_snapshot = state.snapshot().cloned().ok_or("missing snapshot")?;
    prepared_snapshot.filters = state.draft_filters().cloned().ok_or("missing draft")?;
    let request_id = export_request.request_id;
    assert!(state.mark_dispatched(export_request.generation, request_id));
    let progress = ClipExportProgress {
        input_events: 100,
        input_triggers: 10,
        selected_events: 25,
        selected_triggers: 4,
        decoded_sensor_bytes: 2_048,
        output_payload_bytes: 1_024,
    };
    let progress_event = ReplayAnalysisProgressEvent {
        generation: export_request.generation,
        request_id,
        progress: progress.clone(),
    };
    assert!(state.intake_progress(progress_event));
    assert_eq!(state.export_progress(), Some(&progress));
    let stale_progress = ReplayAnalysisProgressEvent {
        generation: ReplaySessionGeneration(9),
        request_id,
        progress: ClipExportProgress::default(),
    };
    assert!(!state.intake_progress(stale_progress));
    let decreasing_progress = ReplayAnalysisProgressEvent {
        generation: export_request.generation,
        request_id,
        progress: ClipExportProgress {
            input_events: 50,
            input_triggers: 10,
            selected_events: 25,
            selected_triggers: 4,
            decoded_sensor_bytes: 2_048,
            output_payload_bytes: 1_024,
        },
    };
    assert!(!state.intake_progress(decreasing_progress));
    assert!(state.can_cancel_export());
    state.activate(ReplayPanelAction::CancelExport);
    assert!(state.export_cancel_requested());
    let cancels = state.take_outbound_export_cancels();
    assert_eq!(cancels.len(), 1);
    assert_eq!(
        cancels.first().map(|cancel| cancel.export_request_id),
        Some(request_id)
    );
    let cancelled = ReplayAnalysisResult {
        generation: export_request.generation,
        request_id,
        outcome: ReplayAnalysisOutcome::ExportCancelled("operator cancelled".into()),
    };
    assert!(state.intake_result(cancelled, None));
    assert!(!state.export_cancel_requested());
    assert!(state.pending_request().is_none());
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("cancelled"))
    );

    state.activate(ReplayPanelAction::SelectExportMode(
        ClipExportMode::FilteredDerived,
    ));
    assert!(!state.export_enabled());
    state.activate(ReplayPanelAction::ExportClip);
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("at least one applied filter"))
    );
    assert!(state.outbox_requests().is_empty());

    let mut derived_snapshot = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    derived_snapshot.timeline.playback = PlaybackSelection::Committed(range);
    derived_snapshot
        .filters
        .filters
        .push(ReplayFilterSpec::TemporalRange(
            crate::replay_analysis::TemporalRangeFilter {
                start_us: 200_000,
                end_us_exclusive: 800_000,
            },
        ));
    state.activate(ReplayPanelAction::AddFilter(ReplayFilterKind::Polarity));
    assert!(state.export_mode_hint().is_some());
    assert!(!state.export_enabled());
    assert!(state.filters_dirty());
    assert!(derived_snapshot.validate().is_ok());
    assert!(prepared_snapshot.validate().is_ok());
    Ok(())
}

#[test]
fn scrub_paint_settles_only_on_matching_frame_and_rejects_stale_sequence()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.begin_scrub().map_err(|error| error.to_string())?;
    state
        .update_scrub(1_500_000)
        .map_err(|error| error.to_string())?;
    let request_id = state
        .release_scrub()
        .map_err(|error| error.to_string())?
        .ok_or("release scrub must queue a seek")?;
    let request = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(request.request_id, request_id);
    assert_eq!(
        request.operation,
        ReplayOperation::Seek {
            sensor_time_us: 1_500_000,
            reset_temporal_state: true
        }
    );
    assert!(state.intake_result(
        applied_result(&request, snapshot_at(1_500_000).map_err(boxed)?, true),
        None
    ));
    assert!(state.last_scrub_paint_latency().is_none());
    assert!(!state.preview_frame_painted(5, 1_400_000));
    assert!(state.last_scrub_paint_latency().is_none());
    assert!(state.preview_frame_painted(6, 1_500_000));
    assert!(state.last_scrub_paint_latency().is_some());
    assert!(!state.preview_frame_painted(6, 1_500_000));
    assert!(!state.preview_frame_painted(4, 1_500_000));
    Ok(())
}

#[test]
fn stale_generation_and_unknown_request_results_are_rejected()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.activate(ReplayPanelAction::TogglePlayback);
    let request = take_one(&mut state).map_err(boxed)?;
    let wrong_generation = ReplayAnalysisResult {
        generation: ReplaySessionGeneration(2),
        request_id: request.request_id,
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot: snapshot_base().map_err(boxed)?,
            temporal_state_reset: false,
        },
    };
    assert!(!state.intake_result(wrong_generation, None));
    let wrong_request = ReplayAnalysisResult {
        generation: request.generation,
        request_id: ReplayRequestId(999),
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot: snapshot_at(BASE_CURSOR_US).map_err(boxed)?,
            temporal_state_reset: false,
        },
    };
    assert!(!state.intake_result(wrong_request, None));
    assert!(state.pending_request().is_some());
    assert!(state.mark_dispatched(request.generation, request.request_id));
    let mut playing = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    playing.timeline.playing = true;
    assert!(state.intake_result(applied_result(&request, playing, false), None));
    assert_eq!(state.connected_generation(), Some(GENERATION));

    let older = state
        .intake_timeline_snapshot(ReplaySessionGeneration(2), snapshot_base().map_err(boxed)?)
        .map_err(|error| error.to_string())?;
    assert!(!older);
    let wrong_source = state
        .intake_timeline_for_source(
            99,
            ReplaySessionGeneration(4),
            snapshot_base().map_err(boxed)?,
        )
        .map_err(|error| error.to_string())?;
    assert!(!wrong_source);
    let newer = state
        .intake_timeline_snapshot(ReplaySessionGeneration(4), snapshot_base().map_err(boxed)?)
        .map_err(|error| error.to_string())?;
    assert!(newer);
    assert_eq!(
        state.connected_generation(),
        Some(ReplaySessionGeneration(4))
    );
    let stale_after_reconnect = ReplayAnalysisResult {
        generation: GENERATION,
        request_id: request.request_id,
        outcome: ReplayAnalysisOutcome::Applied {
            snapshot: snapshot_at(BASE_CURSOR_US).map_err(boxed)?,
            temporal_state_reset: false,
        },
    };
    assert!(!state.intake_result(stale_after_reconnect, None));
    Ok(())
}

#[test]
fn request_deadline_expiry_clears_pending_state() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.activate(ReplayPanelAction::TogglePlayback);
    let request = take_one(&mut state).map_err(boxed)?;
    let deadline = state
        .request_deadline()
        .ok_or("request must have a deadline")?;
    assert!(state.pending_request().is_some());
    assert!(!state.expire_request_at(Instant::now()));
    assert!(state.expire_request_at(deadline + Duration::from_secs(1)));
    assert!(state.pending_request().is_none());
    assert!(state.request_deadline().is_none());
    assert!(state.last_message().is_some());
    assert_eq!(request.generation, GENERATION);
    Ok(())
}

#[test]
fn wheel_and_pinch_coalesce_to_latest_seek_target() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.set_track_geometry(0.0, 100.0);
    assert!(state.scrub_by_scroll(100.0, 0.0, 100.0));
    let first = take_one(&mut state).map_err(boxed)?;
    assert_eq!(
        first.operation,
        ReplayOperation::Seek {
            sensor_time_us: END_US,
            reset_temporal_state: true
        }
    );
    assert!(state.mark_dispatched(first.generation, first.request_id));
    assert!(state.scrub_by_scroll(-50.0, 0.0, 100.0));
    assert!(state.scrub_by_scroll(-50.0, 0.0, 100.0));
    assert!(state.outbox_requests().is_empty());
    assert_eq!(state.scroll_seek.latest_target_us, Some(0));
    assert!(state.intake_result(
        applied_result(&first, snapshot_at(END_US).map_err(boxed)?, true),
        None
    ));
    let coalesced = take_one(&mut state).map_err(boxed)?;
    assert_eq!(
        coalesced.operation,
        ReplayOperation::Seek {
            sensor_time_us: 0,
            reset_temporal_state: true
        }
    );
    assert!(state.mark_dispatched(coalesced.generation, coalesced.request_id));
    assert!(state.intake_result(
        applied_result(&coalesced, snapshot_at(0).map_err(boxed)?, true),
        None
    ));
    assert!(state.scrub_by_pinch(0.2, 100.0));
    let pinch = take_one(&mut state).map_err(boxed)?;
    assert!(matches!(
        pinch.operation,
        ReplayOperation::Seek {
            reset_temporal_state: true,
            ..
        }
    ));
    Ok(())
}

#[test]
fn range_drag_selects_half_open_range_and_requests_loop() -> Result<(), Box<dyn std::error::Error>>
{
    let mut state = ready_state().map_err(boxed)?;
    state.set_track_geometry(0.0, 100.0);
    assert!(state.begin_range_drag(20.0, RangeDragMode::New, 100.0));
    assert!(state.update_range_drag(60.0));
    let dragged = state.range_drag_range().ok_or("expected draft range")?;
    assert_eq!(dragged.start_us, 400_000);
    assert_eq!(dragged.end_us_exclusive, 1_200_001);
    let request_id = state
        .finish_range_drag()
        .ok_or("range drag must queue a request")?;
    let request = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(request.request_id, request_id);
    assert_eq!(
        request.operation,
        ReplayOperation::SelectRange {
            range: SensorTimeRange::new(400_000, 1_200_001)?
        }
    );
    let mut selected = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    selected.timeline.playback =
        PlaybackSelection::Committed(SensorTimeRange::new(400_000, 1_200_001)?);
    assert!(state.intake_result(applied_result(&request, selected, true), None));
    assert_eq!(
        state.selected_range(),
        Some(SensorTimeRange::new(400_000, 1_200_001)?)
    );
    let loop_request = take_one(&mut state).map_err(boxed)?;
    assert_eq!(
        loop_request.operation,
        ReplayOperation::SetPlaybackLoop { enabled: true }
    );
    Ok(())
}

#[test]
fn transport_journey_pause_then_deferred_step_speed_home_end_and_loop()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    let space = key_event(Key::Text(" ".into()), Mods::default());
    assert!(state.on_key(&space));
    let play = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        play.operation,
        ReplayOperation::SetPlayback { playing: true }
    );
    let mut playing = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    playing.timeline.playing = true;
    assert!(state.intake_result(applied_result(&play, playing, false), None));
    assert_eq!(state.playback_label(), "⏸ Pause");

    state.activate(ReplayPanelAction::StepBackward);
    let pause = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        pause.operation,
        ReplayOperation::SetPlayback { playing: false }
    );
    let mut paused = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    paused.timeline.playing = false;
    assert!(state.intake_result(applied_result(&pause, paused, false), None));
    let step = take_one(&mut state).map_err(boxed)?;
    assert_eq!(
        step.operation,
        ReplayOperation::StepBackward {
            from_sensor_time_us: BASE_CURSOR_US,
            to_sensor_time_us: BASE_CURSOR_US - 1_000,
            reset_temporal_state: true
        }
    );
    assert!(state.mark_dispatched(step.generation, step.request_id));
    assert!(state.intake_result(
        applied_result(
            &step,
            snapshot_at(BASE_CURSOR_US - 1_000).map_err(boxed)?,
            true
        ),
        None
    ));

    state.activate(ReplayPanelAction::JumpStart);
    let home = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        home.operation,
        ReplayOperation::Seek {
            sensor_time_us: 0,
            reset_temporal_state: true
        }
    );
    assert!(state.intake_result(
        applied_result(&home, snapshot_at(0).map_err(boxed)?, true),
        None
    ));
    state.activate(ReplayPanelAction::JumpEnd);
    let end = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        end.operation,
        ReplayOperation::Seek {
            sensor_time_us: END_US,
            reset_temporal_state: true
        }
    );
    assert!(state.intake_result(
        applied_result(&end, snapshot_at(END_US).map_err(boxed)?, true),
        None
    ));

    state.activate(ReplayPanelAction::SelectRate(ReplayRate::Double));
    let speed = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(speed.operation, ReplayOperation::SetRate { rate: 2.0 });
    let mut fast = snapshot_at(END_US).map_err(boxed)?;
    fast.timeline.rate = 2.0;
    assert!(state.intake_result(applied_result(&speed, fast, false), None));
    let fast_forward = key_event(Key::Text(">".into()), Mods::default());
    assert!(state.on_key(&fast_forward));
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("fastest"))
    );
    assert!(state.outbox_requests().is_empty());

    let toggle_loop = key_event(
        Key::Text("l".into()),
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert!(state.on_key(&toggle_loop));
    let loop_on = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        loop_on.operation,
        ReplayOperation::SetPlaybackLoop { enabled: true }
    );
    let mut looped = snapshot_at(END_US).map_err(boxed)?;
    looped.timeline.rate = 2.0;
    looped.timeline.playback_loop = true;
    assert!(state.intake_result(applied_result(&loop_on, looped, false), None));
    assert!(state.playback_loop_enabled());
    Ok(())
}

#[test]
fn set_in_out_clear_range_and_timecode_seek_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = ready_state().map_err(boxed)?;
    state.activate(ReplayPanelAction::SetOutPoint);
    let out_request = dispatch_one(&mut state).map_err(boxed)?;
    assert_eq!(
        out_request.operation,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: u128::from(BASE_CURSOR_US)
        }
    );
    let mut out_snapshot = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    out_snapshot.timeline.playback = PlaybackSelection::OutPointExclusive {
        out_point_us_exclusive: u128::from(BASE_CURSOR_US),
    };
    assert!(state.intake_result(applied_result(&out_request, out_snapshot, false), None));
    state.activate(ReplayPanelAction::SetInPoint);
    assert!(
        state
            .last_message()
            .is_some_and(|message| message.contains("in point must come before the out point"))
    );
    assert!(state.outbox_requests().is_empty());

    let mut fresh = ready_state().map_err(boxed)?;
    fresh.activate(ReplayPanelAction::SetInPoint);
    let in_request = dispatch_one(&mut fresh).map_err(boxed)?;
    assert_eq!(
        in_request.operation,
        ReplayOperation::SetInPoint {
            sensor_time_us: BASE_CURSOR_US
        }
    );
    let mut in_snapshot = snapshot_at(BASE_CURSOR_US).map_err(boxed)?;
    in_snapshot.timeline.playback = PlaybackSelection::InPoint {
        in_point_us: BASE_CURSOR_US,
    };
    assert!(fresh.intake_result(applied_result(&in_request, in_snapshot, false), None));

    let mut range_state = ready_state().map_err(boxed)?;
    let selected = SensorTimeRange::new(200_000, 800_000)?;
    let mut range_snapshot = snapshot_base().map_err(boxed)?;
    range_snapshot.timeline.playback = PlaybackSelection::Committed(selected);
    range_snapshot.timeline.playback_loop = true;
    let accept = range_state
        .intake_timeline_snapshot(ReplaySessionGeneration(4), range_snapshot)
        .map_err(|error| error.to_string())?;
    assert!(accept);
    range_state.activate(ReplayPanelAction::ClearRange);
    let clear = take_one(&mut range_state).map_err(boxed)?;
    let full_range = SensorTimeRange::new(0, u128::from(END_US) + 1)?;
    assert_eq!(
        clear.operation,
        ReplayOperation::SetRange { range: full_range }
    );
    assert!(range_state.mark_dispatched(clear.generation, clear.request_id));
    let mut cleared = snapshot_base().map_err(boxed)?;
    cleared.timeline.playback = PlaybackSelection::Committed(full_range);
    cleared.timeline.playback_loop = true;
    assert!(range_state.intake_result(applied_result(&clear, cleared, false), None));
    let loop_off = take_one(&mut range_state).map_err(boxed)?;
    assert_eq!(
        loop_off.operation,
        ReplayOperation::SetPlaybackLoop { enabled: false }
    );

    let mut time_state = ready_state().map_err(boxed)?;
    assert!(time_state.begin_time_edit());
    assert_eq!(time_state.timecode_text(), "00:01.000000");
    time_state.set_timecode_text("00:01.500");
    assert!(time_state.submit_time_edit());
    assert!(!time_state.editing_timecode());
    let seek = dispatch_one(&mut time_state).map_err(boxed)?;
    assert_eq!(
        seek.operation,
        ReplayOperation::Seek {
            sensor_time_us: 1_500_000,
            reset_temporal_state: true
        }
    );
    assert!(time_state.intake_result(
        applied_result(&seek, snapshot_at(1_500_000).map_err(boxed)?, true),
        None
    ));
    assert!(time_state.begin_time_edit());
    time_state.set_timecode_text("00:03.000");
    assert!(!time_state.submit_time_edit());
    assert!(time_state.editing_timecode());
    assert_eq!(
        time_state.time_edit_error(),
        Some("Choose a time inside this recording.")
    );
    assert!(time_state.outbox_requests().is_empty());
    time_state.set_timecode_text("00:02.000");
    assert!(time_state.submit_time_edit());
    let end_seek = take_one(&mut time_state).map_err(boxed)?;
    assert_eq!(
        end_seek.operation,
        ReplayOperation::Seek {
            sensor_time_us: END_US,
            reset_temporal_state: true
        }
    );

    let mut editing = ready_state().map_err(boxed)?;
    assert!(editing.begin_time_edit());
    let space = key_event(Key::Text(" ".into()), Mods::default());
    assert!(!editing.on_key(&space));
    assert!(editing.outbox_requests().is_empty());
    let escape = key_event(Key::Escape, Mods::default());
    assert!(editing.on_key(&escape));
    assert!(!editing.editing_timecode());
    Ok(())
}

#[test]
fn rune_view_exposes_transport_timeline_filters_export_and_rerun_keys() -> Result<(), String> {
    let state = app_with_replay(ready_state()?);
    let mut runtime = Runtime::new(state, view, (1100.0, 800.0), Env::new(true, 1.0));
    runtime.frame(0.0);
    for key in [
        "replay-analysis-root",
        "replay-analysis-panel",
        "replay-transport-section",
        "replay-current-time",
        "replay-play-pause",
        "replay-seek-back",
        "replay-seek-forward",
        "replay-step-back",
        "replay-step-forward",
        "replay-speed-menu",
        "replay-set-in",
        "replay-set-out",
        "replay-clear-range",
        "replay-loop-toggle",
        "replay-transport-status",
        "replay-timeline-section",
        "replay-timeline-scrubber",
        "replay-timeline-track",
        "replay-activity-on-0",
        "replay-activity-on-1",
        "replay-activity-off-1",
        "replay-activity-off-2",
        "replay-prev-step-target",
        "replay-next-step-target",
        "replay-filter-drawer-toggle",
        "replay-rerun-section",
        "replay-native-job-status",
        "replay-rerun-details-toggle",
        "replay-export-section",
        "replay-secondary-tools-toggle",
        "replay-export-mode-original",
        "replay-export-mode-derived",
        "replay-export-clip",
        "replay-compact-actions",
        "replay-compact-status",
    ] {
        if runtime.presented(key).is_none() {
            return Err(format!("expected presented key {key}"));
        }
    }
    assert!(runtime.find_by_role("slider", "Replay scrubber").is_ok());
    assert!(runtime.find_by_role("button", "Export and Details").is_ok());
    runtime.click("replay-filter-drawer-toggle");
    runtime.frame(0.0);
    if !runtime.state.replay.filter_drawer.is_open() {
        return Err("filter drawer toggle did not open the drawer".into());
    }
    for key in ["replay-filter-add-toggle", "replay-filter-rail"] {
        if runtime.presented(key).is_none() {
            return Err(format!("expected presented key {key}"));
        }
    }
    runtime.click("replay-filter-add-toggle");
    runtime.frame(0.0);
    if runtime
        .presented("replay-filter-add-temporal-range")
        .is_none()
    {
        return Err("filter choices were not presented".into());
    }
    runtime.click("replay-filter-add-temporal-range");
    runtime.frame(0.0);
    assert_eq!(
        runtime
            .state
            .replay
            .draft_filters()
            .map(|filters| filters.filters.len()),
        Some(1)
    );
    if runtime.presented("replay-filter-select-0").is_none() {
        return Err("draft filter row was not presented".into());
    }
    runtime.click("replay-filter-select-0");
    runtime.frame(0.0);
    if runtime.presented("replay-filter-editor").is_none() {
        return Err("filter editor was not presented".into());
    }
    Ok(())
}

#[test]
fn rune_view_click_and_key_wire_to_playback_and_compact_height() -> Result<(), String> {
    let state = app_with_replay(ready_state()?);
    let mut runtime = Runtime::new(state, view, (1100.0, 800.0), Env::new(true, 1.0));
    runtime.frame(0.0);
    runtime.click("replay-play-pause");
    runtime.frame(0.0);
    let requests = runtime.state.replay.outbox_requests();
    if requests.len() != 1
        || !matches!(
            requests.first().map(|request| &request.operation),
            Some(ReplayOperation::SetPlayback { playing: true })
        )
    {
        return Err("play button did not queue playback".into());
    }
    let mut wide = Runtime::new(
        app_with_replay(ready_state()?),
        view,
        (1100.0, 900.0),
        Env::new(true, 1.0),
    );
    wide.frame(0.0);
    if wide.presented("replay-compact-actions").is_some() {
        return Err("wide viewport must not use compact layout".into());
    }
    if wide.presented("replay-wide-layout").is_none() {
        return Err("wide viewport marker was not presented".into());
    }
    Ok(())
}
