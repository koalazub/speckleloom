use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use flatbuffers::FlatBufferBuilder;

mod wire {
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
    pub use capture::wire::*;
}

struct CameraSession {
    child: Child,
    input: Option<ChildStdin>,
    packets: Receiver<Result<Vec<u8>, String>>,
    deadline: Instant,
}

impl CameraSession {
    fn start(recording_duration: Duration) -> Self {
        let executable = std::env::var_os("PROPHESEE_NATIVE_WORKER")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_capture_native")));
        let mut child = Command::new(executable)
            .args(["camera", "--accumulation-ms", "20"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the real native camera worker");
        let input = child.stdin.take();
        let mut output = child.stdout.take().unwrap();
        let (sender, packets) = mpsc::sync_channel(4);
        thread::spawn(move || {
            loop {
                let mut prefix = [0u8; 4];
                match output.read_exact(&mut prefix) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(error) => {
                        let _ = sender.send(Err(error.to_string()));
                        break;
                    }
                }
                let length = u32::from_le_bytes(prefix) as usize;
                if !(8..=4 * 1024 * 1024).contains(&length) {
                    let _ = sender.send(Err(format!("invalid native packet length {length}")));
                    break;
                }
                let mut packet = vec![0; length + 4];
                packet[..4].copy_from_slice(&prefix);
                if let Err(error) = output.read_exact(&mut packet[4..]) {
                    let _ = sender.send(Err(error.to_string()));
                    break;
                }
                if sender.send(Ok(packet)).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            packets,
            deadline: Instant::now() + recording_duration + Duration::from_secs(30),
        }
    }

    fn next(&self) -> Vec<u8> {
        self.packets
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("camera must make real protocol progress before the safety deadline")
            .expect("native worker output must remain valid")
    }

    fn command(&mut self, kind: wire::CommandKind, path: Option<&str>) {
        let mut builder = FlatBufferBuilder::new();
        let path = path.map(|path| builder.create_string(path));
        let command = wire::Command::create(
            &mut builder,
            &wire::CommandArgs {
                kind,
                path,
                accumulation_ms: 20,
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version: 1,
                payload_type: wire::Payload::Command,
                payload: Some(command.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        let input = self.input.as_mut().unwrap();
        input.write_all(builder.finished_data()).unwrap();
        input.flush().unwrap();
    }
}

impl Drop for CameraSession {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn envelope(packet: &[u8]) -> wire::Envelope<'_> {
    assert!(flatbuffers::buffer_has_identifier(packet, "PCAP", true));
    let value = wire::size_prefixed_root_as_envelope(packet).unwrap();
    assert_eq!(value.version(), 1);
    if let Some(error) = value.payload_as_session_error() {
        panic!(
            "native camera error: {}: {}",
            error.category().unwrap_or(""),
            error.message().unwrap_or("")
        );
    }
    value
}

#[test]
fn native_camera_streams_records_and_resumes_after_controls() {
    let directory = std::env::temp_dir().join(format!(
        "prophesee-native-camera-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let recording = directory.join("camera-bench-not-a-research-trial.mcap");
    let recording_seconds = std::env::var("PROPHESEE_CAMERA_RECORD_SECONDS")
        .map(|value| {
            value
                .parse::<u64>()
                .expect("valid camera recording duration")
        })
        .unwrap_or(1);
    assert!((1..=300).contains(&recording_seconds));
    let mut session = CameraSession::start(Duration::from_secs(recording_seconds));
    let started = Instant::now();
    let mut frames = 0u64;
    let mut last_sequence = 0;
    let mut first_clock = None;
    let mut last_clock = 0;
    let mut total_events = 0;
    let mut ages = Vec::new();
    let mut maximum_backlog = 0;
    while frames < 5 {
        let packet = session.next();
        let value = envelope(&packet);
        if let Some(frame) = value.payload_as_frame() {
            assert!(frame.sequence() > last_sequence);
            assert_eq!(
                frame.pixels().unwrap().len(),
                (frame.width() * frame.height()) as usize
            );
            assert!(frame.sensor_width() >= frame.width());
            assert!(frame.sensor_height() >= frame.height());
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
    session.command(
        wire::CommandKind::StartRecording,
        Some(recording.to_str().unwrap()),
    );
    let recording_clock = last_clock;
    let mut acknowledged = false;
    while !acknowledged
        || last_clock.saturating_sub(recording_clock) < recording_seconds * 1_000_000
    {
        let packet = session.next();
        let value = envelope(&packet);
        if let Some(frame) = value.payload_as_frame() {
            assert!(frame.sequence() > last_sequence);
            last_sequence = frame.sequence();
            last_clock = frame.sensor_clock_us();
            frames += 1;
        }
        if let Some(diagnostics) = value.payload_as_diagnostics() {
            let acquisition = diagnostics.acquisition().unwrap();
            total_events = acquisition.total_events();
            maximum_backlog = maximum_backlog.max(acquisition.backlog());
            ages.push(acquisition.delivery_latency_ms());
            if let Some(recording_state) = diagnostics.recording() {
                if recording_state.phase() == wire::RecordingPhase::Recording {
                    acknowledged = true;
                    assert!(recording.exists());
                }
                assert_ne!(recording_state.phase(), wire::RecordingPhase::Failed);
            }
        }
    }
    session.command(wire::CommandKind::PausePreview, None);
    let paused_total = loop {
        let packet = session.next();
        if let Some(diagnostics) = envelope(&packet).payload_as_diagnostics() {
            if diagnostics
                .preview()
                .is_some_and(|preview| preview.paused())
            {
                break diagnostics.acquisition().unwrap().total_events();
            }
        }
    };
    loop {
        let packet = session.next();
        if let Some(diagnostics) = envelope(&packet).payload_as_diagnostics() {
            if diagnostics.acquisition().unwrap().total_events() > paused_total {
                break;
            }
        }
    }
    session.command(wire::CommandKind::ResumePreview, None);
    loop {
        let packet = session.next();
        if let Some(frame) = envelope(&packet).payload_as_frame() {
            assert!(frame.sequence() > last_sequence);
            break;
        }
    }
    session.command(wire::CommandKind::StopRecording, None);
    let (events_written, triggers_written, bytes_written) = loop {
        let packet = session.next();
        if let Some(diagnostics) = envelope(&packet).payload_as_diagnostics() {
            let recording_state = diagnostics.recording().unwrap();
            assert_ne!(recording_state.phase(), wire::RecordingPhase::Failed);
            if recording_state.phase() == wire::RecordingPhase::Completed {
                assert!(recording_state.finalized());
                break (
                    recording_state.events_written(),
                    recording_state.triggers_written(),
                    recording_state.bytes_written(),
                );
            }
        }
    };
    assert!(events_written > 0);
    assert_eq!(fs::metadata(&recording).unwrap().len(), bytes_written);
    session.command(wire::CommandKind::Shutdown, None);
    session.input.take();
    loop {
        let packet = session.next();
        if let Some(finished) = envelope(&packet).payload_as_session_finished() {
            assert!(finished.error().is_none());
            assert!(finished.total_events() >= total_events);
            break;
        }
    }
    while session.packets.recv_timeout(Duration::from_secs(5)).is_ok() {}
    assert!(session.child.wait().unwrap().success());
    let python = std::env::var_os("PROPHESEE_READER_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".venv/bin/python"));
    let readback = Command::new(python)
        .args(["-I", "-B", "-c", "import pathlib,sys; sys.path.insert(0,sys.argv[1]); import binding_bootstrap; from capture_replay import open_replay; p=pathlib.Path(sys.argv[2]); packets,device=open_replay(p); n=t=0;\nfor events,triggers,_ in packets:\n n+=len(events.t); t+=len(triggers.t)\nassert (n,t)==(int(sys.argv[3]),int(sys.argv[4])),(n,t,sys.argv[3:]); print(f'CAMERA_MCAP_READBACK events={n} triggers={t} bytes={p.stat().st_size} device={device.name}/{device.serial}')"])
        .arg(std::env::var_os("PROPHESEE_READER_SOURCE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")))
        .arg(&recording)
        .arg(events_written.to_string())
        .arg(triggers_written.to_string())
        .output()
        .unwrap();
    assert!(
        readback.status.success(),
        "{}",
        String::from_utf8_lossy(&readback.stderr)
    );
    println!("{}", String::from_utf8_lossy(&readback.stdout));
    ages.sort_by(f64::total_cmp);
    let p95_age_ms = ages
        .get(ages.len().saturating_sub(1) * 95 / 100)
        .copied()
        .unwrap_or(0.0);
    println!(
        "CAMERA_NATIVE_MEASURE frames={frames} acquisition_events={total_events} sensor_span_us={} elapsed_ms={:.3} driver_to_worker_p95_ms={p95_age_ms:.3} max_driver_backlog={maximum_backlog} artifact={}",
        last_clock.saturating_sub(first_clock.unwrap()),
        started.elapsed().as_secs_f64() * 1000.0,
        recording.display()
    );
    assert!(frames >= 5);
    assert!(p95_age_ms < 200.0, "driver-to-worker age exceeds 200 ms");
}
