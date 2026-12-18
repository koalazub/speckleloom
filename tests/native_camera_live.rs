#[path = "support/workspace.rs"]
mod workspace;

use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use capture_protocol_core::{CommandKind, wire};
use workspace::TempWorkspace;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "unknown panic payload".to_owned()
    }
}

struct CameraSession {
    child: Child,
    input: Option<ChildStdin>,
    packets: Receiver<Result<Vec<u8>, String>>,
    reader: Option<thread::JoinHandle<()>>,
    deadline: Instant,
    exited: bool,
}

impl CameraSession {
    fn start(recording_duration: Duration, workspace: &TempWorkspace) -> TestResult<Self> {
        let executable = match std::env::var_os("PROPHESEE_NATIVE_WORKER") {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(env!("CARGO_BIN_EXE_capture_native")),
        };
        let mut command = Command::new(executable);
        command
            .args(["camera", "--accumulation-ms", "20"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        workspace.apply_environment(&mut command);
        let mut child = command.spawn()?;
        let input = child.stdin.take();
        let Some(mut output) = child.stdout.take() else {
            return Err("native camera worker has no piped stdout".into());
        };
        let (sender, packets) = mpsc::sync_channel(4);
        let reader = thread::spawn(move || {
            loop {
                let mut prefix = [0u8; 4];
                match output.read_exact(&mut prefix) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(error) => {
                        if let Err(send_error) = sender.send(Err(error.to_string())) {
                            eprintln!("native camera packet channel closed: {send_error}");
                        }
                        break;
                    }
                }
                let length = u32::from_le_bytes(prefix) as usize;
                if !(8..=4 * 1024 * 1024).contains(&length) {
                    if let Err(send_error) =
                        sender.send(Err(format!("invalid native packet length {length}")))
                    {
                        eprintln!("native camera packet channel closed: {send_error}");
                    }
                    break;
                }
                let mut payload = vec![0_u8; length];
                if let Err(error) = output.read_exact(&mut payload) {
                    if let Err(send_error) = sender.send(Err(error.to_string())) {
                        eprintln!("native camera packet channel closed: {send_error}");
                    }
                    break;
                }
                let mut packet = Vec::with_capacity(prefix.len() + payload.len());
                packet.extend_from_slice(&prefix);
                packet.extend_from_slice(&payload);
                if let Err(send_error) = sender.send(Ok(packet)) {
                    eprintln!("native camera packet channel closed: {send_error}");
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            packets,
            reader: Some(reader),
            deadline: Instant::now() + recording_duration + Duration::from_secs(30),
            exited: false,
        })
    }

    fn next(&self) -> TestResult<Vec<u8>> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        match self.packets.recv_timeout(remaining) {
            Ok(Ok(packet)) => Ok(packet),
            Ok(Err(error)) => Err(format!("native worker output failed: {error}").into()),
            Err(error) => Err(format!(
                "camera must make real protocol progress before the safety deadline (remaining={remaining:?}): {error}"
            )
            .into()),
        }
    }

    fn command(&mut self, kind: CommandKind, path: Option<&str>) -> TestResult<()> {
        let path = match path {
            Some(path) => path,
            None => "",
        };
        let packet = capture_protocol_core::encode_command(kind, path, 20)?;
        let Some(input) = self.input.as_mut() else {
            return Err("native camera worker stdin pipe is unavailable".into());
        };
        input.write_all(&packet)?;
        input.flush()?;
        Ok(())
    }

    fn wait_for_exit(mut self) -> TestResult<bool> {
        drop(self.input.take());
        let status = self.child.wait()?;
        self.exited = true;
        if let Some(reader) = self.reader.take() {
            match reader.join() {
                Ok(()) => {}
                Err(payload) => {
                    return Err(format!(
                        "camera packet reader thread panicked: {}",
                        panic_payload_message(payload.as_ref())
                    )
                    .into());
                }
            }
        }
        Ok(status.success())
    }
}

impl Drop for CameraSession {
    fn drop(&mut self) {
        drop(self.input.take());
        if !self.exited {
            match self.child.try_wait() {
                Ok(None) => {
                    if let Err(error) = self.child.kill()
                        && error.kind() != std::io::ErrorKind::InvalidInput
                    {
                        eprintln!("camera worker kill failed during cleanup: {error}");
                    }
                }
                Ok(Some(_)) => {}
                Err(error) => {
                    eprintln!("camera worker try_wait failed during cleanup: {error}");
                }
            }
            if let Err(error) = self.child.wait() {
                eprintln!("camera worker wait failed during cleanup: {error}");
            }
        }
        if let Some(reader) = self.reader.take() {
            match reader.join() {
                Ok(()) => {}
                Err(payload) => eprintln!(
                    "camera packet reader thread panicked during cleanup: {}",
                    panic_payload_message(payload.as_ref())
                ),
            }
        }
    }
}

fn envelope(packet: &[u8]) -> TestResult<wire::Envelope<'_>> {
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err("native camera packet is missing the PCAP identifier".into());
    }
    let value = wire::size_prefixed_root_as_envelope(packet)?;
    if value.version() != 1 {
        return Err(format!(
            "native camera envelope protocol version {} is unsupported",
            value.version()
        )
        .into());
    }
    if let Some(error) = value.payload_as_session_error() {
        let category = error
            .category()
            .ok_or("native camera session error is missing its category")?;
        let message = error
            .message()
            .ok_or("native camera session error is missing its message")?;
        return Err(format!("native camera error: {category}: {message}").into());
    }
    Ok(value)
}

#[test]
fn envelope_rejects_missing_identifier_and_surfaces_session_errors() -> TestResult<()> {
    let missing_identifier = match envelope(&[0_u8; 12]) {
        Ok(_) => return Err("packet without PCAP identifier must be rejected".into()),
        Err(error) => error,
    };
    assert_eq!(
        missing_identifier.to_string(),
        "native camera packet is missing the PCAP identifier"
    );
    let packet = capture_protocol_core::encode_session_error("camera_unavailable", "no device")?;
    let session_error = match envelope(&packet) {
        Ok(_) => return Err("session error packet must not decode as a valid value".into()),
        Err(error) => error,
    };
    assert_eq!(
        session_error.to_string(),
        "native camera error: camera_unavailable: no device"
    );
    Ok(())
}

#[test]
#[ignore = "live camera hardware test; run with just camera-test"]
fn native_camera_streams_records_and_resumes_after_controls() -> TestResult<()> {
    let workspace = TempWorkspace::new()?;
    let recording = workspace.path("camera-bench-not-a-research-trial.mcap");
    let recording_seconds = match std::env::var("PROPHESEE_CAMERA_RECORD_SECONDS") {
        Ok(value) => value.parse::<u64>()?,
        Err(std::env::VarError::NotPresent) => 1,
        Err(std::env::VarError::NotUnicode(value)) => {
            return Err(
                format!("PROPHESEE_CAMERA_RECORD_SECONDS is not valid UTF-8: {value:?}").into(),
            );
        }
    };
    assert!(
        (1..=300).contains(&recording_seconds),
        "recording seconds {recording_seconds} outside 1..=300"
    );
    let mut session = CameraSession::start(Duration::from_secs(recording_seconds), &workspace)?;
    let started = Instant::now();
    let mut frames = 0u64;
    let mut last_sequence = 0;
    let mut first_clock = None;
    let mut last_clock = 0;
    let mut total_events = 0;
    let mut ages = Vec::new();
    let mut maximum_backlog = 0;
    while frames < 5 {
        let packet = session.next()?;
        let value = envelope(&packet)?;
        if let Some(frame) = value.payload_as_frame() {
            assert!(
                frame.sequence() > last_sequence,
                "frame sequence {} did not advance past {last_sequence}",
                frame.sequence()
            );
            let pixels = frame
                .pixels()
                .ok_or("native camera frame is missing its pixel payload")?;
            assert_eq!(
                pixels.len(),
                (frame.width() * frame.height()) as usize,
                "camera frame pixel payload length mismatch for {}x{}",
                frame.width(),
                frame.height()
            );
            assert!(
                frame.sensor_width() >= frame.width(),
                "frame width {} exceeds sensor width {}",
                frame.width(),
                frame.sensor_width()
            );
            assert!(
                frame.sensor_height() >= frame.height(),
                "frame height {} exceeds sensor height {}",
                frame.height(),
                frame.sensor_height()
            );
            last_sequence = frame.sequence();
            first_clock.get_or_insert(frame.sensor_clock_us());
            last_clock = frame.sensor_clock_us();
            frames += 1;
        }
    }
    assert!(
        !recording.exists(),
        "preview alone must not create a recording"
    );
    let recording_path = recording.to_str().ok_or_else(|| {
        format!(
            "camera recording path is not valid UTF-8: {}",
            recording.display()
        )
    })?;
    session.command(CommandKind::StartRecording, Some(recording_path))?;
    let recording_clock = last_clock;
    let mut acknowledged = false;
    while !acknowledged
        || last_clock.saturating_sub(recording_clock) < recording_seconds * 1_000_000
    {
        let packet = session.next()?;
        let value = envelope(&packet)?;
        if let Some(frame) = value.payload_as_frame() {
            assert!(
                frame.sequence() > last_sequence,
                "frame sequence {} did not advance past {last_sequence} during recording",
                frame.sequence()
            );
            last_sequence = frame.sequence();
            last_clock = frame.sensor_clock_us();
            frames += 1;
        }
        if let Some(diagnostics) = value.payload_as_diagnostics() {
            let acquisition = diagnostics
                .acquisition()
                .ok_or("camera diagnostics packet is missing acquisition state")?;
            total_events = acquisition.total_events();
            maximum_backlog = maximum_backlog.max(acquisition.backlog());
            ages.push(acquisition.delivery_latency_ms());
            if let Some(recording_state) = diagnostics.recording() {
                if recording_state.phase() == wire::RecordingPhase::Recording {
                    acknowledged = true;
                }
                if recording_state.phase() == wire::RecordingPhase::Failed {
                    return Err(format!(
                        "recording failed: error={:?} outcome={:?}",
                        recording_state.error(),
                        recording_state.outcome()
                    )
                    .into());
                }
            }
        }
    }
    assert!(recording.exists(), "recording file was not created");
    session.command(CommandKind::PausePreview, None)?;
    let paused_total = loop {
        let packet = session.next()?;
        if let Some(diagnostics) = envelope(&packet)?.payload_as_diagnostics()
            && diagnostics
                .preview()
                .is_some_and(|preview| preview.paused())
        {
            let acquisition = diagnostics
                .acquisition()
                .ok_or("camera diagnostics packet is missing acquisition state after pausing")?;
            break acquisition.total_events();
        }
    };
    loop {
        let packet = session.next()?;
        if let Some(diagnostics) = envelope(&packet)?.payload_as_diagnostics() {
            let acquisition = diagnostics
                .acquisition()
                .ok_or("camera diagnostics packet is missing acquisition state while paused")?;
            if acquisition.total_events() > paused_total {
                break;
            }
        }
    }
    session.command(CommandKind::ResumePreview, None)?;
    loop {
        let packet = session.next()?;
        if let Some(frame) = envelope(&packet)?.payload_as_frame() {
            assert!(
                frame.sequence() > last_sequence,
                "frame sequence {} did not advance past {last_sequence} after resume",
                frame.sequence()
            );
            break;
        }
    }
    session.command(CommandKind::StopRecording, None)?;
    let (events_written, _triggers_written, bytes_written) = loop {
        let packet = session.next()?;
        if let Some(diagnostics) = envelope(&packet)?.payload_as_diagnostics() {
            let recording_state = diagnostics.recording().ok_or(
                "camera diagnostics packet while stopping recording is missing recording state",
            )?;
            if recording_state.phase() == wire::RecordingPhase::Failed {
                return Err(format!(
                    "recording stop failed: error={:?} outcome={:?}",
                    recording_state.error(),
                    recording_state.outcome()
                )
                .into());
            }
            if recording_state.phase() == wire::RecordingPhase::Completed {
                assert!(
                    recording_state.finalized(),
                    "completed recording was not finalized"
                );
                break (
                    recording_state.events_written(),
                    recording_state.triggers_written(),
                    recording_state.bytes_written(),
                );
            }
        }
    };
    assert!(
        events_written > 0,
        "recording finalized with no events written"
    );
    assert_eq!(
        fs::metadata(&recording)?.len(),
        bytes_written,
        "recording file size disagrees with finalized bytes_written"
    );
    session.command(CommandKind::Shutdown, None)?;
    loop {
        let packet = session.next()?;
        if let Some(finished) = envelope(&packet)?.payload_as_session_finished() {
            assert!(
                finished.error().is_none(),
                "camera session finished with error: {:?}",
                finished.error()
            );
            assert!(
                finished.total_events() >= total_events,
                "camera finished total events {} below observed {total_events}",
                finished.total_events()
            );
            break;
        }
    }
    let exit_success = session.wait_for_exit()?;
    assert!(exit_success, "camera worker exited unsuccessfully");
    ages.sort_by(f64::total_cmp);
    let p95_index = ages.len().saturating_sub(1) * 95 / 100;
    let p95_age_ms = ages
        .get(p95_index)
        .copied()
        .ok_or("camera produced no acquisition delivery latency samples")?;
    let first_clock = first_clock.ok_or("camera produced no frame sensor clock")?;
    println!(
        "CAMERA_NATIVE_MEASURE frames={frames} acquisition_events={total_events} sensor_span_us={} elapsed_ms={:.3} driver_to_worker_p95_ms={p95_age_ms:.3} max_driver_backlog={maximum_backlog} artifact={}",
        last_clock.saturating_sub(first_clock),
        started.elapsed().as_secs_f64() * 1000.0,
        recording.display()
    );
    assert!(frames >= 5, "expected at least 5 frames, got {frames}");
    assert!(
        p95_age_ms < 200.0,
        "driver-to-worker age exceeds 200 ms: {p95_age_ms}"
    );
    Ok(())
}
