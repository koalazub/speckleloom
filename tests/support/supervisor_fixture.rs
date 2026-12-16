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

fn main() {
    let invoked = env::args().next().unwrap_or_default();
    if let Some(mode) = Path::new(&invoked)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.rsplit_once("-fixture-"))
        .map(|(_, mode)| mode)
    {
        lifecycle(mode);
    }
    let mut arguments = env::args().skip(1);
    let mut payload = None;
    let mut stderr = None;
    let mut exit = 0_i32;
    let mut hold_stdin = false;
    let mut ignore_sigint = false;
    let mut stall = false;
    let mut announce = false;
    let mut announce_job = false;
    let mut recording = None;
    let mut failed = false;
    let mut slow_ms = 0_u64;
    let mut ready = None;
    let mut completed_worker = false;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--payload" => payload = arguments.next(),
            "--stderr" => stderr = arguments.next(),
            "--exit" => {
                exit = arguments
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(1);
            }
            "--hold-stdin" => hold_stdin = true,
            "--ignore-sigint" => ignore_sigint = true,
            "--stall" => stall = true,
            "--announce" => announce = true,
            "--announce-job" => announce_job = true,
            "--termination" => recording = arguments.next().map(PathBuf::from),
            "--failed" => failed = true,
            "--slow-ms" => {
                slow_ms = arguments
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
            }
            "--ready" => ready = arguments.next(),
            "--completed" => {}
            "--completed-worker" => completed_worker = true,
            "--lifecycle" => {
                lifecycle(arguments.next().as_deref().expect("lifecycle mode"));
            }
            other => panic!("unknown supervisor fixture argument {other}"),
        }
    }
    if ignore_sigint {
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
        }
    }
    if completed_worker {
        let finished = capture_protocol_core::encode_session_finished(0, 0.0, None)
            .expect("fixture finished packet");
        assert!(finished.len() <= FINISHED_PACKET_BYTES);
        unsafe {
            FINISHED_PACKET[..finished.len()].copy_from_slice(&finished);
        }
        FINISHED_LENGTH.store(finished.len(), Ordering::Release);
        unsafe {
            libc::signal(
                libc::SIGINT,
                finish_on_signal as *const () as libc::sighandler_t,
            );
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
        let bytes = fs::read(path).expect("read supervisor fixture payload");
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&bytes).expect("write supervisor payload");
        stdout.flush().expect("flush supervisor payload");
    }
    if let Some(path) = stderr {
        let bytes = fs::read(path).expect("read supervisor stderr fixture");
        let mut handle = std::io::stderr().lock();
        handle.write_all(&bytes).expect("write supervisor stderr");
        handle.flush().expect("flush supervisor stderr");
    }
    if announce {
        eprintln!("fixture pid={}", process::id());
    }
    if announce_job {
        println!("JOB_PID={}", process::id());
    }
    if hold_stdin {
        let mut byte = [0_u8; 1];
        let _ = std::io::stdin().read(&mut byte);
    }
    if stall {
        loop {
            unsafe {
                libc::pause();
            }
        }
    }
    process::exit(exit);
}

fn termination(path: &Path, failed: bool, slow_ms: u64) -> ! {
    use capture_protocol_core::{encode_session_error, encode_session_finished};
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
    let info = NativeDeviceInfo {
        name: "owned synthetic termination fixture".into(),
        serial: "synthetic".into(),
        width: 32,
        height: 24,
    };
    let mut recorder =
        NativeRecorder::start(path, &info, None).expect("start termination fixture recording");
    let mut wake = [0_i32; 2];
    assert_eq!(unsafe { libc::pipe(wake.as_mut_ptr()) }, 0);
    WAKE_FD.store(wake[1], Ordering::Release);
    unsafe {
        libc::signal(
            libc::SIGINT,
            wake_on_sigint as *const () as libc::sighandler_t,
        );
    }
    eprintln!("CAPTURE_PID={}", process::id());
    recorder
        .submit(std::sync::Arc::new(NativeBatch {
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
        }))
        .expect("submit termination fixture batch");
    let mut byte = [0_u8; 1];
    unsafe {
        libc::read(wake[0], byte.as_mut_ptr().cast(), 1);
        libc::close(wake[0]);
        libc::close(wake[1]);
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
    let _ = recorder.finish();
    let mut stdout = std::io::stdout().lock();
    if let Some(error) = error {
        stdout
            .write_all(
                &encode_session_error("recording", error).expect("encode fixture session error"),
            )
            .expect("write termination fixture session error");
    }
    stdout
        .write_all(
            &encode_session_finished(2, 0.65, error).expect("encode fixture session finished"),
        )
        .expect("write termination fixture session finished");
    stdout.flush().expect("flush termination fixture output");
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
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
            }
            println!("READY_PID={}", process::id());
            loop {
                unsafe {
                    libc::pause();
                }
            }
        }
        "flood" => {
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
            }
            println!("READY_PID={}", process::id());
            let stdout = thread::spawn(|| {
                let mut output = std::io::stdout().lock();
                let payload = [0xff; 1024];
                loop {
                    output.write_all(&payload).unwrap();
                }
            });
            let stderr = thread::spawn(|| {
                let mut output = std::io::stderr().lock();
                let payload = [0xfe; 1024];
                loop {
                    output.write_all(&payload).unwrap();
                }
            });
            let _ = stdout.join();
            let _ = stderr.join();
            unreachable!("flood writers exited")
        }
        "job" => {
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
                libc::signal(
                    libc::SIGTERM,
                    exit_on_sigint as *const () as libc::sighandler_t,
                );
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
            assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
            let holder = unsafe { libc::fork() };
            assert!(holder >= 0);
            if holder == 0 {
                unsafe {
                    libc::close(descriptors[0]);
                    libc::signal(libc::SIGINT, libc::SIG_IGN);
                    libc::write(descriptors[1], b"R".as_ptr().cast(), 1);
                    libc::close(descriptors[1]);
                }
                loop {
                    unsafe {
                        libc::pause();
                    }
                }
            }
            unsafe {
                libc::close(descriptors[1]);
                let mut ready = [0_u8; 1];
                assert_eq!(libc::read(descriptors[0], ready.as_mut_ptr().cast(), 1), 1);
                libc::close(descriptors[0]);
            }
            println!("HOLDER_PID={holder}");
            println!("CLI_PID={}", process::id());
            std::io::stdout().flush().unwrap();
            unsafe {
                libc::_exit(0);
            }
        }
        "sentinels" => {
            unsafe {
                libc::signal(
                    libc::SIGINT,
                    exit_on_sigint as *const () as libc::sighandler_t,
                );
            }
            let mut stdout = std::io::stdout().lock();
            let mut stderr = std::io::stderr().lock();
            for fd in [&mut stdout as &mut dyn Write, &mut stderr as &mut dyn Write] {
                for _ in 0..128 {
                    fd.write_all("μ".repeat(4096).as_bytes()).unwrap();
                }
                fd.write_all(&[0xff, 0xfe, b'\n']).unwrap();
            }
            stdout
                .write_all(b"STDOUT_SENTINEL_\xff_\xce\xbc\nPCAP_EVENT_SOURCE_VIEWER\t4321\n")
                .unwrap();
            stderr
                .write_all(b"PCAP_EVENT_PROGRESS\texport\t50\t100\nSTDERR_SENTINEL_\xff\n")
                .unwrap();
            stdout.flush().unwrap();
            stderr.flush().unwrap();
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
            std::io::stderr()
                .write_all(b"FINAL_UNTERMINATED_SENTINEL")
                .unwrap();
            process::exit(0);
        }
        other => panic!("unknown lifecycle mode {other}"),
    }
}
