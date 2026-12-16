use crate::*;

pub(crate) fn supervisor_is_active(supervisor: &Supervisor) -> bool {
    supervisor.snapshot().phase.is_active()
}

pub(crate) fn source_from_default(default_source: settings::DefaultSource) -> Source {
    match default_source {
        settings::DefaultSource::Camera => Source::Camera,
        settings::DefaultSource::Replay => Source::Replay,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameraDiscoveryOrigin {
    Startup,
    Manual,
    UsbEvent,
}

pub(crate) fn replay_analysis_failure(source: Source, snapshot: &Snapshot) -> Option<String> {
    if source != Source::Replay || snapshot.phase != Phase::Error {
        return None;
    }
    Some(
        session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors).map_or_else(
            || snapshot.message.clone(),
            |diagnostic| diagnostic.copy_text(),
        ),
    )
}

pub(crate) fn replay_completion(
    reason: Option<CompletionReason>,
) -> replay_selection::ReplayCompletion {
    match reason {
        Some(CompletionReason::NaturalEnd) => replay_selection::ReplayCompletion::NaturalEnd,
        Some(CompletionReason::OperatorStop) => replay_selection::ReplayCompletion::OperatorStop,
        Some(CompletionReason::Failed) | None => replay_selection::ReplayCompletion::Failure,
    }
}

pub(crate) fn replay_completion_status(
    completion: replay_selection::ReplayCompletion,
) -> &'static str {
    match completion {
        replay_selection::ReplayCompletion::NaturalEnd => {
            "Replay finished. Replay from Start to watch it again."
        }
        replay_selection::ReplayCompletion::OperatorStop => {
            "Replay stopped. Replay from Start to watch it again."
        }
        replay_selection::ReplayCompletion::Failure => {
            "Replay ended with an error. Check the details, then try again."
        }
    }
}

pub(crate) fn replay_worker_arguments(
    replay_path: &Path,
    accumulation_ms: u32,
    preview_fps: u16,
    playback: replay_selection::PlaybackSelection,
    playback_loop: bool,
) -> Vec<String> {
    let mut arguments = vec![
        "replay".into(),
        "--input".into(),
        replay_path.display().to_string(),
        "--accumulation-ms".into(),
        accumulation_ms.to_string(),
        "--preview-fps".into(),
        preview_fps.to_string(),
    ];
    if let Some(range) = playback.committed() {
        arguments.extend([
            "--playback-start-us".into(),
            range.start_us.to_string(),
            "--playback-end-us-exclusive".into(),
            u64::try_from(range.end_us_exclusive)
                .unwrap_or(u64::MAX)
                .to_string(),
        ]);
    }
    if playback_loop {
        arguments.push("--playback-loop".into());
    }
    arguments
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordingRenameOutcome {
    Applied,
    Rejected,
}

pub(crate) fn normalize_mcap_destination(mut path: PathBuf) -> PathBuf {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        path.set_extension("mcap");
    }
    path
}

pub(crate) fn display<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "Unavailable".into())
}

pub(crate) fn phase_name(phase: &Phase) -> &'static str {
    match phase {
        Phase::Idle => "Idle",
        Phase::Starting => "Starting",
        Phase::Running => "Running",
        Phase::Stopping => "Stopping",
        Phase::Completed => "Completed",
        Phase::Error => "Error",
    }
}

pub(crate) fn recording_phase_name(
    phase: Option<capture_protocol::wire::RecordingPhase>,
) -> &'static str {
    match phase {
        Some(capture_protocol::wire::RecordingPhase::Idle) => "Idle",
        Some(capture_protocol::wire::RecordingPhase::Starting) => "Starting",
        Some(capture_protocol::wire::RecordingPhase::Recording) => "Recording",
        Some(capture_protocol::wire::RecordingPhase::Flushing) => "Flushing",
        Some(capture_protocol::wire::RecordingPhase::Completed) => "Completed",
        Some(capture_protocol::wire::RecordingPhase::Failed) => "Failed",
        _ => "Unavailable",
    }
}

pub(crate) fn piezo_phase_name(phase: Option<capture_protocol::wire::PiezoPhase>) -> &'static str {
    match phase {
        Some(capture_protocol::wire::PiezoPhase::Streaming) => "Streaming",
        Some(capture_protocol::wire::PiezoPhase::Connecting) => "Connecting",
        Some(capture_protocol::wire::PiezoPhase::Failed) => "Failed",
        Some(capture_protocol::wire::PiezoPhase::Absent) => "Absent",
        _ => "Unavailable",
    }
}

pub(crate) fn bench_failure_details(
    bench: &native_instruments::BenchInstrumentsUpdate,
) -> Vec<(&'static str, &str)> {
    let mut details = Vec::new();
    for (label, state) in [
        ("Waveform generator", &bench.wavegen_setup),
        ("Oscilloscope", &bench.scope_setup),
    ] {
        if let native_instruments::InstrumentSetupState::Failed {
            technical_detail, ..
        } = state
            && !technical_detail.trim().is_empty()
        {
            details.push((label, technical_detail.as_str()));
        }
    }
    details
}

pub(crate) fn bench_diagnostics_lines(
    bench: &native_instruments::BenchInstrumentsUpdate,
    targets: native_instruments::BenchInstrumentTargets,
) -> Vec<String> {
    let wavegen_targeted = targets.includes_wavegen();
    let scope_targeted = targets.includes_scope();
    let mut lines = vec![
        format!(
            "Targets: wavegen {}, scope {}",
            wavegen_targeted, scope_targeted
        ),
        format!(
            "Wavegen setup: {}",
            instrument_setup_token(&bench.wavegen_setup)
        ),
        format!("Scope setup: {}", scope_setup_token(&bench.scope_setup)),
        format!(
            "Wavegen display: {}",
            bench_display_token(&bench.wavegen_display)
        ),
        format!(
            "Scope display: {}",
            bench_display_token(&bench.scope_display)
        ),
    ];
    for (label, detail) in bench_failure_details(bench) {
        lines.push(format!("{label} technical detail: {detail}"));
    }
    lines
}

pub(crate) fn technical_diagnostics_text(
    snapshot: &Snapshot,
    source: Source,
    bench: &native_instruments::BenchInstrumentsUpdate,
    bench_targets: native_instruments::BenchInstrumentTargets,
) -> String {
    let mut lines = vec![
        format!("Source: {}", source.label()),
        format!("Phase: {}", phase_name(&snapshot.phase)),
        format!("Output bytes: {}", snapshot.output_bytes),
    ];
    lines.push("Bench instruments".to_owned());
    lines.extend(bench_diagnostics_lines(bench, bench_targets));
    if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
        lines.push(format!(
            "Session generation: {}",
            diagnostics.session_generation
        ));
        lines.push(format!(
            "Diagnostic sequence: {}",
            diagnostics.diagnostic_sequence
        ));
    }
    if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
        let acquisition = &diagnostics.acquisition;
        lines.push("Acquisition".to_owned());
        lines.push(format!(
            "Total events: {}",
            display(acquisition.total_events)
        ));
        lines.push(format!(
            "Positive events: {}",
            display(acquisition.positive_events)
        ));
        lines.push(format!(
            "Negative events: {}",
            display(acquisition.negative_events)
        ));
        lines.push(format!(
            "Total rate Hz: {}",
            display(acquisition.total_rate_hz)
        ));
        lines.push(format!("Backlog: {}", display(acquisition.backlog)));
        lines.push(format!(
            "Dropped packets: {}",
            display(acquisition.dropped_packets)
        ));
        lines.push(format!(
            "Delivery latency ms: {}",
            display(acquisition.delivery_latency_ms)
        ));
        lines.push("Recording".to_owned());
        lines.push(format!(
            "Phase: {}",
            recording_phase_name(diagnostics.recording.phase)
        ));
        lines.push(format!(
            "Bytes written: {}",
            display(diagnostics.recording.bytes_written)
        ));
        lines.push(format!(
            "Events written: {}",
            display(diagnostics.recording.events_written)
        ));
        lines.push(format!(
            "Triggers written: {}",
            display(diagnostics.recording.triggers_written)
        ));
        lines.push(format!("Finalized: {}", diagnostics.recording.finalized));
        lines.push(format!(
            "Error: {}",
            diagnostics.recording.error.as_deref().unwrap_or("None")
        ));
        lines.push("Preview".to_owned());
        lines.push(format!(
            "Frame sequence: {}",
            display(diagnostics.preview.sequence)
        ));
        lines.push(format!("FPS: {}", display(diagnostics.preview.fps)));
        lines.push(format!(
            "Accumulation ms: {}",
            display(diagnostics.preview.accumulation_ms)
        ));
        lines.push(format!("Paused: {}", diagnostics.preview.paused));
        lines.push(format!(
            "Skipped batches: {}",
            display(diagnostics.preview.skipped_batches)
        ));
        lines.push(format!(
            "Processing ms: {}",
            display(diagnostics.preview.processing_ms)
        ));
        lines.push("Visualization".to_owned());
        lines.push(format!(
            "Sampled events: {}",
            display(diagnostics.visualization.sampled_events)
        ));
        lines.push(format!(
            "Skipped batches: {}",
            display(diagnostics.visualization.skipped_batches)
        ));
        lines.push(format!(
            "Queue bytes: {}",
            display(diagnostics.visualization.queue_bytes)
        ));
        lines.push(format!(
            "Error: {}",
            diagnostics.visualization.error.as_deref().unwrap_or("None")
        ));
        lines.push("Piezo".to_owned());
        lines.push(format!(
            "Phase: {}",
            piezo_phase_name(diagnostics.piezo.phase)
        ));
        lines.push(format!(
            "Port: {}",
            diagnostics.piezo.port.as_deref().unwrap_or("Unavailable")
        ));
        lines.push(format!(
            "Samples received: {}",
            display(diagnostics.piezo.samples_received)
        ));
    } else {
        lines.push("Diagnostics: Unavailable".to_owned());
    }
    lines.join("\n")
}

pub(crate) fn recording_file_size_bytes(
    snapshot: &Snapshot,
    recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    has_recording_path: bool,
) -> Option<u64> {
    snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.bytes_written)
        .or_else(|| {
            (matches!(
                recording_phase,
                Some(
                    capture_protocol::wire::RecordingPhase::Completed
                        | capture_protocol::wire::RecordingPhase::Failed
                )
            ) && has_recording_path)
                .then_some(snapshot.output_bytes)
        })
}

pub(crate) const PIEZO_METRIC_BAND_COUNT: usize = 48;

pub(crate) fn piezo_metric_band_buckets(
    buckets: &[piezo_graph::PiezoBucket],
) -> Vec<design_controls::QuantileBandBucket> {
    if buckets.is_empty() {
        return Vec::new();
    }
    let stride = buckets.len().div_ceil(PIEZO_METRIC_BAND_COUNT);
    let mut bands = Vec::with_capacity(buckets.len().div_ceil(stride));
    for chunk in buckets.chunks(stride) {
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        let mut q1_sum = 0.0_f32;
        let mut median_sum = 0.0_f32;
        let mut q3_sum = 0.0_f32;
        for bucket in chunk {
            min = min.min(bucket.min_mv);
            max = max.max(bucket.max_mv);
            q1_sum += bucket.q1_mv;
            median_sum += bucket.median_mv;
            q3_sum += bucket.q3_mv;
        }
        let count = chunk.len() as f32;
        bands.push(design_controls::QuantileBandBucket {
            min,
            q1: q1_sum / count,
            median: median_sum / count,
            q3: q3_sum / count,
            max,
        });
    }
    bands
}

pub(crate) fn telemetry_details_label(showing: bool) -> &'static str {
    if showing {
        "Hide Metrics"
    } else {
        "Show All Metrics"
    }
}

pub(crate) fn session_details_label(showing: bool) -> &'static str {
    if showing {
        "Hide Details"
    } else {
        "Show Details"
    }
}

pub(crate) fn recording_context_summary(snapshot: &Snapshot) -> String {
    if snapshot.recording_context_locked {
        "Context frozen for this recording.".into()
    } else if snapshot.recording_context.intent
        == native_stream_types::recording_context::RecordingIntent::ResearchDeclared
    {
        "Next recording: research (operator-declared).".into()
    } else {
        "Next recording: bench capture.".into()
    }
}

pub(crate) fn voice_listener_caption(status: &voice_commands::VoiceListenerStatus) -> String {
    let text = match status {
        voice_commands::VoiceListenerStatus::Stopped => "Voice stopped.".to_owned(),
        voice_commands::VoiceListenerStatus::Listening => "Voice listening.".to_owned(),
        voice_commands::VoiceListenerStatus::Paused => {
            "Voice paused while Capture is inactive.".to_owned()
        }
        voice_commands::VoiceListenerStatus::HexUnavailable => {
            "Voice needs Hex running.".to_owned()
        }
        voice_commands::VoiceListenerStatus::Failed(reason) => {
            format!("Voice failed: {reason}")
        }
    };
    let normalized = normalize_sentence_joins(&text);
    let trimmed = normalized.trim_end().trim_end_matches('.').trim_end();
    format!("{trimmed}.")
}
