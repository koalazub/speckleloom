use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
    thread,
    time::Duration,
};

const FINISHED_PACKET_BYTES: usize = 64;
static mut FINISHED_PACKET: [u8; FINISHED_PACKET_BYTES] = [0; FINISHED_PACKET_BYTES];
static FINISHED_LENGTH: AtomicUsize = AtomicUsize::new(0);
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn fixture_failure(message: impl std::fmt::Display) -> ! {
    eprintln!("supervisor_fixture: {message}");
    process::exit(2);
}

fn fixture_expect<T, E: std::fmt::Display>(result: Result<T, E>, context: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => fixture_failure(format!("{context}: {error}")),
    }
}

extern "C" fn wake_on_sigint(_: libc::c_int) {
    let descriptor = WAKE_FD.load(Ordering::Acquire);
    if descriptor >= 0 {
        unsafe {
            libc::write(descriptor, b"x".as_ptr().cast(), 1);
        }
    }
}

extern "C" fn finish_on_signal(_: libc::c_int) {
    let length = FINISHED_LENGTH.load(Ordering::Acquire);
    if length > 0 {
        unsafe {
            libc::write(1, std::ptr::addr_of!(FINISHED_PACKET).cast(), length);
            libc::_exit(0);
        }
    }
    unsafe {
        libc::_exit(0);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(invoked) = env::args_os().next() else {
        return Err("supervisor fixture requires argv[0]".into());
    };
    if let Some(mode) = Path::new(&invoked)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.rsplit_once("-fixture-"))
        .map(|(_, mode)| mode)
    {
        lifecycle(mode);
    }
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    let mut position = 0_usize;
    let mut payload: Option<PathBuf> = None;
    let mut stderr: Option<PathBuf> = None;
    let mut exit = 0_i32;
    let mut hold_stdin = false;
    let mut ignore_sigint = false;
    let mut stall = false;
    let mut announce = false;
    let mut announce_job = false;
    let mut recording: Option<PathBuf> = None;
    let mut failed = false;
    let mut slow_ms = 0_u64;
    let mut ready: Option<String> = None;
    let mut completed_worker = false;
    while let Some(argument) = arguments.get(position) {
        position += 1;
        let Some(argument) = argument.to_str() else {
            return Err("supervisor fixture arguments must be valid UTF-8".into());
        };
        match argument {
            "--payload" => {
                let value = arguments
                    .get(position)
                    .ok_or("--payload requires a path")?;
                position += 1;
                payload = Some(PathBuf::from(value.as_os_str()));
            }
            "--stderr" => {
                let value = arguments
                    .get(position)
                    .ok_or("--stderr requires a path")?;
                position += 1;
                stderr = Some(PathBuf::from(value.as_os_str()));
            }
            "--exit" => {
                let value = arguments.get(position).ok_or("--exit requires a status")?;
                position += 1;
                let value = value
                    .to_str()
                    .ok_or("--exit status must be valid UTF-8")?;
                exit = value.parse::<i32>()?;
            }
            "--hold-stdin" => hold_stdin = true,
            "--ignore-sigint" => ignore_sigint = true,
            "--stall" => stall = true,
            "--announce" => announce = true,
            "--announce-job" => announce_job = true,
            "--termination" => {
                let value = arguments
                    .get(position)
                    .ok_or("--termination requires a path")?;
                position += 1;
                recording = Some(PathBuf::from(value.as_os_str()));
            }
            "--failed" => failed = true,
            "--slow-ms" => {
                let value = arguments
                    .get(position)
                    .ok_or("--slow-ms requires a duration")?;
                position += 1;
                let value = value
                    .to_str()
                    .ok_or("--slow-ms duration must be valid UTF-8")?;
                slow_ms = value.parse::<u64>()?;
            }
            "--ready" => {
                let value = arguments.get(position).ok_or("--ready requires text")?;
                position += 1;
                let value = value
                    .to_str()
                    .ok_or("--ready text must be valid UTF-8")?;
                ready = Some(value.to_owned());
            }
            "--completed" => {}
            "--completed-worker" => completed_worker = true,
            "--lifecycle" => {
                let value = arguments
                    .get(position)
                    .ok_or("--lifecycle requires a mode")?;
                position += 1;
                let mode = value
                    .to_str()
                    .ok_or("--lifecycle mode must be valid UTF-8")?;
                lifecycle(mode);
            }
            other => return Err(format!("unknown supervisor fixture argument {other}").into()),
        }
    }
    if ignore_sigint {
        let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        if previous == libc::SIG_ERR {
            return Err("cannot ignore SIGINT for supervisor fixture".into());
        }
    }
    if completed_worker {
        let finished = capture_protocol_core::encode_session_finished(0, 0.0, None)?;
        if finished.len() > FINISHED_PACKET_BYTES {
            return Err(format!(
                "fixture finished packet {} exceeds {} bytes",
                finished.len(),
                FINISHED_PACKET_BYTES
            )
            .into());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                finished.as_ptr(),
                std::ptr::addr_of_mut!(FINISHED_PACKET).cast::<u8>(),
                finished.len(),
            );
        }
        FINISHED_LENGTH.store(finished.len(), Ordering::Release);
        let previous = unsafe {
            libc::signal(
                libc::SIGINT,
                finish_on_signal as *const () as libc::sighandler_t,
            )
        };
        if previous == libc::SIG_ERR {
            return Err("cannot install completed-worker signal handler".into());
        }
        stall = true;
    }
    if let Some(text) = ready {
        eprintln!("{text}");
    }
    if let Some(path) = recording {
        termination(&path, failed, slow_ms);
    }
    if let Some(path) = payload {
        let bytes = fs::read(&path)?;
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&bytes)?;
        stdout.flush()?;
    }
    if let Some(path) = stderr {
        let bytes = fs::read(&path)?;
        let mut handle = std::io::stderr().lock();
        handle.write_all(&bytes)?;
        handle.flush()?;
    }
    if announce {
        eprintln!("fixture pid={}", process::id());
    }
    if announce_job {
        println!("JOB_PID={}", process::id());
    }
    if hold_stdin {
        let mut byte = [0_u8; 1];
        let bytes_read = std::io::stdin().read(&mut byte)?;
        if bytes_read > byte.len() {
            return Err(format!(
                "stdin read returned {bytes_read} bytes for a one-byte buffer"
            )
            .into());
        }
    }
    if stall {
        loop {
            unsafe {
                libc::pause();
            }
        }
    }
    process::exit(exit)
}

fn termination(path: &Path, failed: bool, slow_ms: u64) -> ! {
    use capture_protocol_core::{encode_session_error, encode_session_finished};
    use native_recording::{NativeRecorder, NativeRecordingFinalizeError};
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
    let info = NativeDeviceInfo {
        name: "owned synthetic termination fixture".into(),
        serial: "synthetic".into(),
        width: 32,
        height: 24,
    };
    let mut recorder = fixture_expect(
        NativeRecorder::start(path, &info, None),
        "start termination fixture recording",
    );
    let mut wake = [0_i32; 2];
    if unsafe { libc::pipe(wake.as_mut_ptr()) } != 0 {
        fixture_failure("create termination wake pipe failed");
    }
    let [wake_read, wake_write] = wake;
    WAKE_FD.store(wake_write, Ordering::Release);
    let previous = unsafe {
        libc::signal(
            libc::SIGINT,
            wake_on_sigint as *const () as libc::sighandler_t,
        )
    };
    if previous == libc::SIG_ERR {
        fixture_failure("install termination wake signal handler failed");
    }
    eprintln!("CAPTURE_PID={}", process::id());
    fixture_expect(
        recorder.submit(std::sync::Arc::new(NativeBatch {
            events: vec![
                NativeEvent {
                    t_us: 100,
                    x: 1,
                    y: 3,
                    on: true,
                },
                NativeEvent {
                    t_us: 110,
                    x: 2,
                    y: 4,
                    on: false,
                },
            ],
            triggers: vec![NativeTrigger {
                t_us: 105,
                id: 3,
                rising: true,
            }],
            sensor_clock_us: 110,
            received_at: std::time::Instant::now(),
            health: None,
        })),
        "submit termination fixture batch",
    );
    let mut byte = [0_u8; 1];
    unsafe {
        if libc::read(wake_read, byte.as_mut_ptr().cast(), 1) != 1 {
            fixture_failure("termination wake read failed");
        }
        libc::close(wake_read);
        libc::close(wake_write);
    }
    WAKE_FD.store(-1, Ordering::Release);
    eprintln!("FLUSH_STARTED");
    thread::sleep(Duration::from_millis(slow_ms));
    let error = if failed {
        recorder.mark_incomplete("synthetic finalization failure".into());
        Some("synthetic finalization failure")
    } else {
        None
    };
    let finish_result = recorder.finish();
    if failed {
        match finish_result {
            Err(NativeRecordingFinalizeError::Incomplete { reason })
                if reason == "synthetic finalization failure" => {}
            Err(other) => fixture_failure(format!(
                "failed termination fixture returned unexpected finalization error: {other}"
            )),
            Ok(_) => fixture_failure("failed termination fixture unexpectedly finalized"),
        }
    } else {
        fixture_expect(finish_result, "finish termination fixture recording");
    }
    let mut stdout = std::io::stdout().lock();
    if let Some(error) = error {
        let packet = fixture_expect(
            encode_session_error("recording", error),
            "encode fixture session error",
        );
        fixture_expect(
            stdout.write_all(&packet),
            "write termination fixture session error",
        );
    }
    let finished = fixture_expect(
        encode_session_finished(2, 0.65, error),
        "encode fixture session finished",
    );
    fixture_expect(
        stdout.write_all(&finished),
        "write termination fixture session finished",
    );
    fixture_expect(stdout.flush(), "flush termination fixture output");
    eprintln!("FLUSH_FINISHED");
    process::exit(if failed { 7 } else { 0 });
}

extern "C" fn exit_on_sigint(_: libc::c_int) {
    unsafe {
        libc::_exit(0);
    }
}

fn lifecycle(mode: &str) -> ! {
    match mode {
        "complete" => {
            println!("COMPLETED_PID={}", process::id());
            process::exit(0);
        }
        "stall" => {
            let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            if previous == libc::SIG_ERR {
                fixture_failure("cannot ignore SIGINT for stall fixture");
            }
            println!("READY_PID={}", process::id());
            loop {
                unsafe {
                    libc::pause();
                }
            }
        }
        "flood" => {
            let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            if previous == libc::SIG_ERR {
                fixture_failure("cannot ignore SIGINT for flood fixture");
            }
            println!("READY_PID={}", process::id());
            let stdout = thread::spawn(|| {
                let mut output = std::io::stdout().lock();
                let payload = [0xff; 1024];
                loop {
                    if let Err(_write_error) = output.write_all(&payload) {
                        return;
                    }
                }
            });
            let stderr = thread::spawn(|| {
                let mut output = std::io::stderr().lock();
                let payload = [0xfe; 1024];
                loop {
                    if let Err(_write_error) = output.write_all(&payload) {
                        return;
                    }
                }
            });
            match stdout.join() {
                Ok(()) => {}
                Err(payload) => fixture_failure(format!(
                    "flood stdout writer panicked: {}",
                    panic_payload_message(payload.as_ref())
                )),
            }
            match stderr.join() {
                Ok(()) => {}
                Err(payload) => fixture_failure(format!(
                    "flood stderr writer panicked: {}",
                    panic_payload_message(payload.as_ref())
                )),
            }
            process::exit(0);
        }
        "job" => {
            let ignored = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            if ignored == libc::SIG_ERR {
                fixture_failure("cannot ignore SIGINT for job fixture");
            }
            let installed = unsafe {
                libc::signal(
                    libc::SIGTERM,
                    exit_on_sigint as *const () as libc::sighandler_t,
                )
            };
            if installed == libc::SIG_ERR {
                fixture_failure("cannot install SIGTERM handler for job fixture");
            }
            println!("JOB_PID={}", process::id());
            loop {
                unsafe {
                    libc::pause();
                }
            }
        }
        "fork-holder" => {
            let mut descriptors = [0_i32; 2];
            if unsafe { libc::pipe(descriptors.as_mut_ptr()) } != 0 {
                fixture_failure("create fork-holder readiness pipe failed");
            }
            let [descriptor_read, descriptor_write] = descriptors;
            let holder = unsafe { libc::fork() };
            if holder < 0 {
                fixture_failure("fork holder failed");
            }
            if holder == 0 {
                unsafe {
                    libc::close(descriptor_read);
                    libc::signal(libc::SIGINT, libc::SIG_IGN);
                    libc::write(descriptor_write, b"R".as_ptr().cast(), 1);
                    libc::close(descriptor_write);
                }
                loop {
                    unsafe {
                        libc::pause();
                    }
                }
            }
            unsafe {
                libc::close(descriptor_write);
            }
            let mut ready = [0_u8; 1];
            let read_result = unsafe { libc::read(descriptor_read, ready.as_mut_ptr().cast(), 1) };
            if read_result != 1 {
                fixture_failure("fork-holder descendant did not signal readiness");
            }
            unsafe {
                libc::close(descriptor_read);
            }
            println!("HOLDER_PID={holder}");
            println!("CLI_PID={}", process::id());
            fixture_expect(
                std::io::stdout().flush(),
                "flush fork-holder identity output",
            );
            unsafe {
                libc::_exit(0);
            }
        }
        "sentinels" => {
            let previous = unsafe {
                libc::signal(
                    libc::SIGINT,
                    exit_on_sigint as *const () as libc::sighandler_t,
                )
            };
            if previous == libc::SIG_ERR {
                fixture_failure("cannot install SIGINT handler for sentinel fixture");
            }
            let mut stdout = std::io::stdout().lock();
            let mut stderr = std::io::stderr().lock();
            for fd in [&mut stdout as &mut dyn Write, &mut stderr as &mut dyn Write] {
                for _ in 0..128 {
                    fixture_expect(
                        fd.write_all("μ".repeat(4096).as_bytes()),
                        "write sentinel bulk output",
                    );
                }
                fixture_expect(
                    fd.write_all(&[0xff, 0xfe, b'\n']),
                    "write sentinel malformed output",
                );
            }
            fixture_expect(
                stdout.write_all(b"STDOUT_SENTINEL_\xff_\xce\xbc\nPCAP_EVENT_SOURCE_VIEWER\t4321\n"),
                "write stdout sentinel",
            );
            fixture_expect(
                stderr.write_all(b"PCAP_EVENT_PROGRESS\texport\t50\t100\nSTDERR_SENTINEL_\xff\n"),
                "write stderr sentinel",
            );
            fixture_expect(stdout.flush(), "flush stdout sentinel");
            fixture_expect(stderr.flush(), "flush stderr sentinel");
            drop(stdout);
            drop(stderr);
            println!("READY_PID={}", process::id());
            loop {
                unsafe {
                    libc::pause();
                }
            }
        }
        "final" => {
            println!("CLI_PID={}", process::id());
            fixture_expect(
                std::io::stderr().write_all(b"FINAL_UNTERMINATED_SENTINEL"),
                "write final stderr sentinel",
            );
            process::exit(0);
        }
        other => fixture_failure(format!("unknown lifecycle mode {other}")),
    }
}
