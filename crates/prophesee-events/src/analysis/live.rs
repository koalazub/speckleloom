use std::{fs::File, io::Write, path::Path, time::Instant};

use rerun::{RecordingStream, RecordingStreamBuilder, log::ChunkBatcherConfig, sink::GrpcSink};

use crate::process::ProcessGuard;
#[cfg(test)]
use crate::process::ProcessId;
use crate::signals::SignalConfig;
use crate::{
    Cancellation, SensorRecord, file_identity, hex_digest, report_progress, scan_mcap_with_context,
    scan_mcap_with_progress, verify_input_unchanged, verify_recording_completion_markers,
};

use super::blueprint::make_blueprint;
use super::config::{AnalysisConfig, AnalysisSummary, RERUN_PIPELINE_BYTES, validate_config};
use super::engine::{AnalysisEngine, ChannelExpectation};
use super::logging::mark_incomplete_status;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewerOwnership {
    Detached,
    #[cfg(test)]
    OwnedProcessGroup,
}

fn incomplete_error(engine: &AnalysisEngine, error: String) -> String {
    match engine.mark_incomplete(&error) {
        Ok(()) => error,
        Err(status_error) => {
            format!("{error}; cannot report incomplete analysis status: {status_error}")
        }
    }
}

pub(super) struct LiveRecordingStream {
    pub(super) rec: Option<RecordingStream>,
    pub(super) port: u16,
    _viewer: ProcessGuard,
}

fn live_recording_stream(
    viewer_executable: &Path,
    spawn_options: &rerun::SpawnOptions,
    signal: SignalConfig,
    ownership: ViewerOwnership,
) -> Result<LiveRecordingStream, String> {
    if !viewer_executable.is_file() {
        return Err(format!(
            "Packaged Rerun viewer executable is missing at {}",
            viewer_executable.display()
        ));
    }
    let spawn_info = rerun::spawn(spawn_options)
        .map_err(|error| format!("could not launch packaged Rerun viewer: {error}"))?;
    let viewer_pid = spawn_info
        .child_pid
        .ok_or_else(|| "Rerun viewer spawn did not return an owned child process".to_string())?;
    let viewer = match ownership {
        ViewerOwnership::Detached => {
            let _ = viewer_pid;
            ProcessGuard::disarmed()
        }
        #[cfg(test)]
        ViewerOwnership::OwnedProcessGroup => ProcessGuard::armed(ProcessId::new(viewer_pid)?),
    };
    let url = format!("rerun+http://127.0.0.1:{}/proxy", spawn_info.port);
    let batcher = ChunkBatcherConfig {
        max_bytes_in_flight: RERUN_PIPELINE_BYTES,
        ..ChunkBatcherConfig::LOW_LATENCY
    };
    let grpc_sink = url
        .parse::<rerun::external::re_uri::ProxyUri>()
        .map(GrpcSink::new)
        .map_err(|error| format!("invalid Rerun gRPC receiver URL: {error}"))?;
    let rec = RecordingStreamBuilder::new("prophesee_event_analysis")
        .with_blueprint(make_blueprint(signal, false))
        .batcher_config(batcher)
        .set_sinks((grpc_sink,))
        .map_err(|error| format!("cannot create live Rerun stream: {error}"))?;
    Ok(LiveRecordingStream {
        rec: Some(rec),
        port: spawn_info.port,
        _viewer: viewer,
    })
}

pub(crate) fn run_live_with_cancellation(
    input: &Path,
    viewer_app: &Path,
    config: AnalysisConfig,
    cancellation: Cancellation<'_>,
) -> Result<AnalysisSummary, String> {
    let viewer_executable = viewer_app.join("Contents/MacOS/Rerun");
    let mut spawn_options = rerun::SpawnOptions {
        executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
        new: true,
        wait_for_bind: false,
        hide_welcome_screen: true,
        ..Default::default()
    };
    spawn_options.extra_args.push("--detach-process".into());
    run_live_with_options_with(
        input,
        &viewer_executable,
        config,
        &spawn_options,
        ViewerOwnership::Detached,
        cancellation,
        &mut |_record| {
            println!("{}", crate::child_progress::LIVE_DATA_LINE);
            std::io::stdout()
                .flush()
                .map_err(|error| format!("cannot report live Rerun data receipt: {error}"))
        },
    )
}

#[cfg(test)]
pub(super) fn run_live_with_options<F>(
    input: &Path,
    viewer_executable: &Path,
    config: AnalysisConfig,
    spawn_options: &rerun::SpawnOptions,
    on_first_data: &mut F,
) -> Result<AnalysisSummary, String>
where
    F: FnMut(&SensorRecord) -> Result<(), String>,
{
    run_live_with_options_with(
        input,
        viewer_executable,
        config,
        spawn_options,
        ViewerOwnership::OwnedProcessGroup,
        Cancellation::none(),
        on_first_data,
    )
}

fn run_live_with_options_with<F>(
    input: &Path,
    viewer_executable: &Path,
    config: AnalysisConfig,
    spawn_options: &rerun::SpawnOptions,
    ownership: ViewerOwnership,
    cancellation: Cancellation<'_>,
    on_first_data: &mut F,
) -> Result<AnalysisSummary, String>
where
    F: FnMut(&SensorRecord) -> Result<(), String>,
{
    let started = Instant::now();
    validate_config(&config)?;
    verify_recording_completion_markers(input)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let mut recording =
        live_recording_stream(viewer_executable, spawn_options, config.signal, ownership)?;
    println!(
        "{}{}",
        crate::child_progress::VIEWER_READY_PREFIX,
        recording.port
    );
    std::io::stdout()
        .flush()
        .map_err(|error| format!("cannot report packaged Rerun viewer readiness: {error}"))?;

    let mut engine = None;
    let first_pass_result = scan_mcap_with_context(
        &mut file,
        &mut |record, context| {
            if engine.is_none() {
                let rec = recording.rec.take().ok_or_else(|| {
                    "live Rerun recording stream was already consumed".to_string()
                })?;
                engine = Some(AnalysisEngine::new_live(
                    input,
                    config.clone(),
                    context,
                    rec,
                )?);
            }
            let engine = engine
                .as_mut()
                .ok_or_else(|| "live analysis engine is unavailable".to_string())?;
            let had_live_data = engine.live_data.is_flushed();
            engine.receive(record)?;
            if !had_live_data && engine.live_data.is_flushed() {
                on_first_data(&record)?;
            }
            Ok(())
        },
        "analyze",
        cancellation,
    );
    let first_pass = match first_pass_result {
        Ok(result) => result,
        Err(error) => {
            if let Some(engine) = engine.as_ref() {
                return Err(incomplete_error(engine, error));
            }
            if let Some(rec) = recording.rec.as_ref()
                && let Err(status_error) = mark_incomplete_status(
                    rec,
                    format!("INCOMPLETE: {error}; no sensor record was validated"),
                )
            {
                return Err(format!(
                    "{error}; cannot report incomplete analysis status: {status_error}"
                ));
            }
            return Err(error);
        }
    };

    if engine.is_none() {
        let rec = recording
            .rec
            .take()
            .ok_or_else(|| "live Rerun recording stream was already consumed".to_string())?;
        engine = Some(AnalysisEngine::new_live(
            input,
            config.clone(),
            first_pass.context,
            rec,
        )?);
    }
    let mut engine = engine
        .take()
        .ok_or_else(|| "live analysis engine is unavailable".to_string())?;
    if let Err(error) = verify_input_unchanged(input, &file, &identity) {
        return Err(incomplete_error(&engine, error));
    }
    engine.origin_us = first_pass
        .stats
        .events
        .first_us
        .into_iter()
        .chain(first_pass.stats.triggers.first_us)
        .min();
    engine.final_sensor_us = first_pass
        .stats
        .events
        .last_us
        .into_iter()
        .chain(first_pass.stats.triggers.last_us)
        .max();
    engine.event_channel = ChannelExpectation::from_present(first_pass.stats.events.count > 0);
    engine.trigger_channel = ChannelExpectation::from_present(first_pass.stats.triggers.count > 0);
    engine.event_first_us = first_pass.stats.events.first_us;
    engine.trigger_first_us = first_pass.stats.triggers.first_us;
    engine.next_boundary_us = engine
        .origin_us
        .map(|origin| super::logging::boundary_at_or_after(origin, config.window_us))
        .transpose()?;
    if let Err(error) = engine.drain_final() {
        return Err(incomplete_error(&engine, error));
    }
    let final_anchor = engine
        .xy_anchor
        .map(|(time, _)| (time, true))
        .or_else(|| first_pass.stats.events.last_us.map(|time| (time, false)))
        .or_else(|| engine.final_sensor_us.map(|time| (time, false)));
    let first_sdk_log_ms = engine.first_sdk_log_ms;
    let warm_log_ms = engine.warm_log_ms;
    let rec = engine
        .rec
        .take()
        .ok_or_else(|| "live Rerun recording stream was already consumed".to_string())?;
    drop(engine);

    let mut final_engine =
        AnalysisEngine::new_live(input, config.clone(), first_pass.context, rec)?;
    final_engine.first_sdk_log_ms = first_sdk_log_ms;
    final_engine.warm_log_ms = warm_log_ms;
    if let Err(error) = final_engine.prepare_final_replay(
        &first_pass.stats,
        &hex_digest(&first_pass.source_sha256),
        final_anchor,
    ) {
        return Err(incomplete_error(&final_engine, error));
    }

    let second_pass = match scan_mcap_with_progress(
        &mut file,
        &mut |record| final_engine.receive(record),
        "spatial",
        cancellation,
    ) {
        Ok(result) => result,
        Err(error) => {
            return Err(incomplete_error(&final_engine, error));
        }
    };
    if second_pass.stats != first_pass.stats
        || second_pass.source_sha256 != first_pass.source_sha256
    {
        let error =
            "MCAP statistics or source bytes changed between live analysis and final spatial pass";
        return Err(incomplete_error(&final_engine, error.into()));
    }
    if let Err(error) = verify_input_unchanged(input, &file, &identity) {
        return Err(incomplete_error(&final_engine, error));
    }
    report_progress("finalize", 0, 0);
    let summary = final_engine.finish(first_pass, cancellation)?;
    println!(
        "Native Rerun live analysis finalized: {} events, {} triggers, origin={} µs, windows={} ({} partial, {} skipped empty), spatial_frames={}/{}, visual_frames={} visual_surfaces={} visual_voxel={} visual_maps={} visual_trigger_windows={} visual_cutoff={}, XY-time={}, live receiver; no RRD archive written, SHA-256={} recording_completion.status={}",
        summary.event_count,
        summary.trigger_count,
        summary
            .origin_sensor_us
            .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
        summary.logged_windows,
        summary.partial_windows,
        summary.skipped_empty_windows,
        summary.spatial_frames_logged,
        summary.spatial_frames_planned_max,
        summary.visual_frames_logged,
        summary.visual_surface_frames_logged,
        summary.visual_voxel_frames_logged,
        summary.visual_map_frames_logged,
        summary.visual_trigger_windows_logged,
        summary.visual_cutoff.as_deref().unwrap_or("not_reached"),
        summary.xy_status,
        summary.source_sha256,
        summary.recording_completion_status
    );
    eprintln!(
        "analysis_stage_ms first_sdk_log={} warm_flush={} retained_budget_bytes={} total_ms={}",
        summary
            .first_sdk_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary
            .warm_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary.retained_budget_bytes,
        started.elapsed().as_millis()
    );
    Ok(summary)
}

pub(crate) fn run_with_cancellation(
    input: &Path,
    output: &Path,
    config: AnalysisConfig,
    cancellation: Cancellation<'_>,
) -> Result<AnalysisSummary, String> {
    let started = Instant::now();
    validate_config(&config)?;
    verify_recording_completion_markers(input)?;
    if input == output {
        return Err("Rerun output must not replace the source MCAP".into());
    }
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let mut latest_rising_trigger = None;
    let mut latest_event = None;
    let first_pass = scan_mcap_with_progress(
        &mut file,
        &mut |record| {
            match record {
                SensorRecord::Event(event) => latest_event = Some(event.t_us),
                SensorRecord::Trigger(trigger) if trigger.rising => {
                    latest_rising_trigger = Some(trigger.t_us)
                }
                SensorRecord::Trigger(_) => {}
            }
            Ok(())
        },
        "validate",
        cancellation,
    )?;
    verify_input_unchanged(input, &file, &identity)?;
    let origin_us = first_pass
        .stats
        .events
        .first_us
        .into_iter()
        .chain(first_pass.stats.triggers.first_us)
        .min();
    let final_sensor_us = first_pass
        .stats
        .events
        .last_us
        .into_iter()
        .chain(first_pass.stats.triggers.last_us)
        .max();
    let anchor = latest_rising_trigger
        .map(|time| (time, true))
        .or_else(|| latest_event.map(|time| (time, false)))
        .or_else(|| final_sensor_us.map(|time| (time, false)));
    let xy_bounds = anchor.map(|(time, _)| {
        let half = config.xy_slab_us / 2;
        let start = time.saturating_sub(half).max(origin_us.unwrap_or(time));
        let end = time.saturating_add(half);
        (start, end)
    });
    let mut engine = AnalysisEngine::new(
        input,
        output,
        &first_pass.stats,
        config,
        &hex_digest(&first_pass.source_sha256),
    )?;
    engine.origin_us = origin_us;
    engine.final_sensor_us = final_sensor_us;
    engine.xy_final_anchor = anchor;
    if let Some((start, end)) = xy_bounds {
        engine.xy_start_us = Some(start);
        engine.xy_end_us = Some(end);
    }
    let second_pass = scan_mcap_with_progress(
        &mut file,
        &mut |record| engine.receive(record),
        "analyze",
        cancellation,
    )?;
    if second_pass.stats != first_pass.stats
        || second_pass.source_sha256 != first_pass.source_sha256
    {
        return Err("MCAP statistics or source bytes changed between analysis passes".into());
    }
    verify_input_unchanged(input, &file, &identity)?;
    report_progress("finalize", 0, 0);
    let output_string = output.display().to_string();
    let signal = engine.config.signal;
    let summary = engine.finish(first_pass, cancellation)?;
    println!(
        "Native Rerun analysis finalized: {} events, {} triggers, origin={} µs, windows={} ({} partial, {} skipped empty), signal_window_us={} signal_bin_us={} signal_grid={}x{}, spatial_frames={}/{}, spatial_omitted={}, spatial_cadence_us={}, spatial_points={} ({} per polarity/view/frame), soft_cutoff={}, XY-time={} raw={} sampled={}, visual_frames={} visual_surfaces={} visual_voxel={} visual_maps={} visual_trigger_windows={} visual_cutoff={}, output={} bytes={} SHA-256={} recording_completion.status={}",
        summary.event_count,
        summary.trigger_count,
        summary
            .origin_sensor_us
            .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
        summary.logged_windows,
        summary.partial_windows,
        summary.skipped_empty_windows,
        signal.window_us,
        signal.bin_us,
        signal.columns,
        signal.rows,
        summary.spatial_frames_logged,
        summary.spatial_frames_planned_max,
        summary.spatial_frames_omitted,
        summary.spatial_cadence_us,
        summary.spatial_points_logged,
        summary.spatial_points_per_polarity_view,
        summary.spatial_cutoff.as_deref().unwrap_or("not reached"),
        summary.xy_status,
        summary
            .xy_raw_events
            .map_or_else(|| "omitted".to_owned(), |value| value.to_string()),
        summary
            .xy_sampled_events
            .map_or_else(|| "omitted".to_owned(), |value| value.to_string()),
        summary.visual_frames_logged,
        summary.visual_surface_frames_logged,
        summary.visual_voxel_frames_logged,
        summary.visual_map_frames_logged,
        summary.visual_trigger_windows_logged,
        summary.visual_cutoff.as_deref().unwrap_or("not_reached"),
        output_string,
        summary.output_bytes,
        summary.source_sha256,
        summary.recording_completion_status
    );
    eprintln!(
        "analysis_stage_ms first_sdk_log={} warm_flush={} retained_budget_bytes={} total_ms={}",
        summary
            .first_sdk_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary
            .warm_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary.retained_budget_bytes,
        started.elapsed().as_millis()
    );
    Ok(summary)
}
