use super::VoiceIntent;
use std::{
    env,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::unix_lifecycle::{
    ProcessGroupId, signal_process_group, signals::Signal, spawn_in_new_process_group,
};

const MAX_TRANSCRIPT_BYTES: usize = 1_048_576;
const HEX_NOT_RUNNING_EXIT_CODE: i32 = 3;
const HEX_NO_SPEECH_EXIT_CODE: i32 = 4;
const NO_SPEECH_RETRY_BASE_MS: u64 = 250;
const NO_SPEECH_RETRY_MAX_MS: u64 = 2_000;

pub(crate) type VoiceWake = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct VoiceListenerContext<'a> {
    pub(crate) hex_bin: &'a Path,
    pub(crate) stop: &'a AtomicBool,
    pub(crate) status: &'a Mutex<VoiceListenerStatus>,
    pub(crate) window_gate: &'a VoiceWindowGate,
    pub(crate) child_pid: &'a Mutex<Option<u32>>,
    pub(crate) wake: Option<VoiceWake>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VoiceListenerStatus {
    Stopped,
    Listening,
    Paused,
    HexUnavailable,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceWindowState {
    Inactive,
    Active,
}

struct VoiceWindowGateState {
    state: Mutex<VoiceWindowState>,
    changed: Condvar,
}

#[derive(Clone)]
pub(crate) struct VoiceWindowGate {
    inner: Arc<VoiceWindowGateState>,
}

impl VoiceWindowGate {
    fn new(active: bool) -> Self {
        Self {
            inner: Arc::new(VoiceWindowGateState {
                state: Mutex::new(if active {
                    VoiceWindowState::Active
                } else {
                    VoiceWindowState::Inactive
                }),
                changed: Condvar::new(),
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, VoiceWindowState> {
        match self.inner.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("voice window gate lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        }
    }

    fn set_active(&self, active: bool) {
        let next = if active {
            VoiceWindowState::Active
        } else {
            VoiceWindowState::Inactive
        };
        let mut guard = self.lock_state();
        if *guard != next {
            *guard = next;
            self.inner.changed.notify_all();
        }
    }

    fn wake(&self) {
        let _guard = self.lock_state();
        self.inner.changed.notify_all();
    }

    fn is_active(&self) -> bool {
        *self.lock_state() == VoiceWindowState::Active
    }
}

pub(crate) fn new_voice_window_gate(active: bool) -> VoiceWindowGate {
    VoiceWindowGate::new(active)
}

pub(crate) fn set_voice_window_active(gate: &VoiceWindowGate, active: bool) {
    gate.set_active(active);
}

pub(crate) fn wake_voice_listener(gate: &VoiceWindowGate) {
    gate.wake();
}

fn wait_for_voice_window(
    gate: &VoiceWindowGate,
    stop: &AtomicBool,
    status: &Mutex<VoiceListenerStatus>,
    wake: Option<&VoiceWake>,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if gate.is_active() {
            return true;
        }
        set_status(status, wake, VoiceListenerStatus::Paused);
        let mut guard = gate.lock_state();
        if *guard == VoiceWindowState::Active {
            return true;
        }
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        guard = match gate.inner.changed.wait(guard) {
            Ok(guard) => guard,
            Err(poisoned) => {
                set_status(
                    status,
                    wake,
                    VoiceListenerStatus::Failed(format!(
                        "voice window wait lock was poisoned: {poisoned}"
                    )),
                );
                return false;
            }
        };
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if *guard == VoiceWindowState::Active {
            return true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryWaitOutcome {
    Ready,
    Inactive,
    Stopped,
}

fn no_speech_retry_delay(consecutive_no_speech: u32) -> Duration {
    let exponent = consecutive_no_speech.min(4);
    let millis = NO_SPEECH_RETRY_BASE_MS
        .saturating_mul(1_u64 << exponent)
        .min(NO_SPEECH_RETRY_MAX_MS);
    Duration::from_millis(millis)
}

fn wait_for_retry_deadline(
    gate: &VoiceWindowGate,
    stop: &AtomicBool,
    deadline: Instant,
) -> RetryWaitOutcome {
    loop {
        if stop.load(Ordering::SeqCst) {
            return RetryWaitOutcome::Stopped;
        }
        let mut guard = gate.lock_state();
        if *guard != VoiceWindowState::Active {
            return RetryWaitOutcome::Inactive;
        }
        let now = Instant::now();
        if now >= deadline {
            return RetryWaitOutcome::Ready;
        }
        let remaining = deadline.saturating_duration_since(now);
        let next = match gate
            .inner
            .changed
            .wait_timeout_while(guard, remaining, |state| *state == VoiceWindowState::Active)
        {
            Ok((next, _)) => next,
            Err(poisoned) => {
                eprintln!("voice retry wait lock was poisoned: {poisoned}");
                return RetryWaitOutcome::Stopped;
            }
        };
        guard = next;
        drop(guard);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HexExitOutcome {
    Success,
    NoSpeech,
    NotRunning,
    Failed(i32),
    TerminatedBySignal,
}

fn classify_hex_exit(code: Option<i32>) -> HexExitOutcome {
    match code {
        Some(0) => HexExitOutcome::Success,
        Some(HEX_NO_SPEECH_EXIT_CODE) => HexExitOutcome::NoSpeech,
        Some(HEX_NOT_RUNNING_EXIT_CODE) => HexExitOutcome::NotRunning,
        Some(code) => HexExitOutcome::Failed(code),
        None => HexExitOutcome::TerminatedBySignal,
    }
}

pub(crate) fn listen_loop<F, U>(
    context: VoiceListenerContext<'_>,
    mut execute: F,
    mut report_unmatched: U,
) -> i32
where
    F: FnMut(VoiceIntent) -> Result<String, String>,
    U: FnMut(&str),
{
    let VoiceListenerContext {
        hex_bin,
        stop,
        status,
        window_gate,
        child_pid,
        wake,
    } = context;
    let mut consecutive_no_speech = 0_u32;
    loop {
        if stop.load(Ordering::SeqCst) {
            set_status(status, wake.as_ref(), VoiceListenerStatus::Stopped);
            return 0;
        }
        let was_inactive = !window_gate.is_active();
        if !wait_for_voice_window(window_gate, stop, status, wake.as_ref()) {
            set_status(status, wake.as_ref(), VoiceListenerStatus::Stopped);
            return 0;
        }
        if was_inactive {
            consecutive_no_speech = 0;
        }
        set_status(status, wake.as_ref(), VoiceListenerStatus::Listening);
        let mut hex_child = match spawn_hex_child(hex_bin) {
            Ok(child) => child,
            Err(error) => {
                set_status(
                    status,
                    wake.as_ref(),
                    VoiceListenerStatus::Failed(format!("failed to start hex dictation: {error}")),
                );
                return 1;
            }
        };
        set_child_pid(child_pid, hex_child.id());
        if stop.load(Ordering::SeqCst) {
            let cleanup = terminate_hex_child(&mut hex_child, child_pid);
            if let Err(error) = cleanup {
                set_status(status, wake.as_ref(), VoiceListenerStatus::Failed(error));
                return 1;
            }
            set_status(status, wake.as_ref(), VoiceListenerStatus::Stopped);
            return 0;
        }
        let Some(mut hex_stdout) = hex_child.stdout.take() else {
            let cleanup = terminate_hex_child(&mut hex_child, child_pid);
            set_status(
                status,
                wake.as_ref(),
                VoiceListenerStatus::Failed(failure_message(
                    "hex dictation stdout was not piped",
                    cleanup,
                )),
            );
            return 1;
        };
        let transcript_bytes = match read_bounded_transcript(&mut hex_stdout) {
            Ok(bytes) => bytes,
            Err(message) => {
                let cleanup = terminate_hex_child(&mut hex_child, child_pid);
                set_status(
                    status,
                    wake.as_ref(),
                    VoiceListenerStatus::Failed(failure_message(message, cleanup)),
                );
                return 1;
            }
        };
        let exit_status = match hex_child.wait() {
            Ok(exit_status) => exit_status,
            Err(error) => {
                clear_child_pid(child_pid, hex_child.id());
                set_status(
                    status,
                    wake.as_ref(),
                    VoiceListenerStatus::Failed(format!(
                        "failed to wait for hex dictation: {error}"
                    )),
                );
                return 1;
            }
        };
        clear_child_pid(child_pid, hex_child.id());
        if stop.load(Ordering::SeqCst) {
            set_status(status, wake.as_ref(), VoiceListenerStatus::Stopped);
            return 0;
        }
        match classify_hex_exit(exit_status.code()) {
            HexExitOutcome::Success => {
                consecutive_no_speech = 0;
            }
            HexExitOutcome::NoSpeech => {
                if !window_gate.is_active() {
                    continue;
                }
                let delay = no_speech_retry_delay(consecutive_no_speech);
                consecutive_no_speech = consecutive_no_speech.saturating_add(1);
                let deadline = Instant::now() + delay;
                match wait_for_retry_deadline(window_gate, stop, deadline) {
                    RetryWaitOutcome::Ready | RetryWaitOutcome::Inactive => continue,
                    RetryWaitOutcome::Stopped => {
                        set_status(status, wake.as_ref(), VoiceListenerStatus::Stopped);
                        return 0;
                    }
                }
            }
            HexExitOutcome::NotRunning => {
                set_status(status, wake.as_ref(), VoiceListenerStatus::HexUnavailable);
                return 1;
            }
            HexExitOutcome::Failed(code) => {
                set_status(
                    status,
                    wake.as_ref(),
                    VoiceListenerStatus::Failed(format!("hex dictation exited with code {code}")),
                );
                return 1;
            }
            HexExitOutcome::TerminatedBySignal => {
                set_status(
                    status,
                    wake.as_ref(),
                    VoiceListenerStatus::Failed("hex dictation terminated by signal".into()),
                );
                return 1;
            }
        }
        if !window_gate.is_active() {
            continue;
        }
        let transcript = String::from_utf8_lossy(&transcript_bytes).into_owned();
        let Some(intent) = VoiceIntent::from_transcript(&transcript) else {
            report_unmatched(&transcript);
            continue;
        };
        if let Err(error) = execute(intent) {
            set_status(status, wake.as_ref(), VoiceListenerStatus::Failed(error));
        }
    }
}

fn failure_message(primary: impl std::fmt::Display, cleanup: Result<(), String>) -> String {
    let primary = primary.to_string();
    match cleanup {
        Ok(()) => primary,
        Err(error) => format!("{primary}; {error}"),
    }
}

fn terminate_hex_child(child: &mut Child, child_pid: &Mutex<Option<u32>>) -> Result<(), String> {
    let pid = child.id();
    let stop_result = child.kill();
    let wait_result = child.wait();
    clear_child_pid(child_pid, pid);
    let mut failures = Vec::new();
    if let Err(error) = stop_result {
        failures.push(format!("failed to stop hex dictation: {error}"));
    }
    if let Err(error) = wait_result {
        failures.push(format!("failed to reap hex dictation: {error}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn set_status(
    status: &Mutex<VoiceListenerStatus>,
    wake: Option<&VoiceWake>,
    value: VoiceListenerStatus,
) {
    let changed = match status.lock() {
        Ok(mut guard) => {
            let changed = *guard != value;
            *guard = value;
            changed
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = VoiceListenerStatus::Failed(
                "voice listener status lock was poisoned; restart voice commands".into(),
            );
            true
        }
    };
    if changed && let Some(wake) = wake {
        wake();
    }
}

fn spawn_hex_child(hex_bin: &Path) -> std::io::Result<Child> {
    let mut command = Command::new(hex_bin);
    command
        .args(["dictation", "start", "--print"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    spawn_in_child_process_group(&mut command)
}

fn spawn_in_child_process_group(command: &mut Command) -> std::io::Result<Child> {
    spawn_in_new_process_group(command)
}

#[derive(Debug)]
enum ChildSignalError {
    InvalidPid {
        pid: u32,
        source: std::io::Error,
    },
    Signal {
        pid: u32,
        source: std::io::Error,
    },
}

impl std::fmt::Display for ChildSignalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPid { pid, source } => {
                write!(formatter, "invalid hex dictation child pid {pid}: {source}")
            }
            Self::Signal { pid, source } => {
                write!(
                    formatter,
                    "failed to stop hex dictation process group {pid}: {source}"
                )
            }
        }
    }
}

impl std::error::Error for ChildSignalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidPid { source, .. } | Self::Signal { source, .. } => Some(source),
        }
    }
}

fn signal_child_pid(pid: u32) -> Result<(), ChildSignalError> {
    let group = ProcessGroupId::from_child_id(pid).map_err(|source| ChildSignalError::InvalidPid {
        pid,
        source,
    })?;
    signal_process_group(group, Signal::Kill).map_err(|source| ChildSignalError::Signal {
        pid,
        source,
    })
}

fn lock_child_pid(child_pid: &Mutex<Option<u32>>) -> MutexGuard<'_, Option<u32>> {
    match child_pid.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("voice child pid lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}

pub(crate) fn kill_child_in_slot(child_pid: &Mutex<Option<u32>>) {
    let pid = lock_child_pid(child_pid).filter(|pid| *pid > 1);
    if let Some(pid) = pid
        && let Err(error) = signal_child_pid(pid)
    {
        eprintln!("{error}");
    }
}

fn set_child_pid(child_pid: &Mutex<Option<u32>>, pid: u32) {
    let mut guard = lock_child_pid(child_pid);
    *guard = Some(pid);
}

fn clear_child_pid(child_pid: &Mutex<Option<u32>>, pid: u32) {
    let mut guard = lock_child_pid(child_pid);
    if *guard == Some(pid) {
        *guard = None;
    }
}

pub(crate) fn hex_binary() -> PathBuf {
    match env::var_os("PROPHESEE_VOICE_HEX") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("hex"),
    }
}

#[derive(Debug)]
enum TranscriptReadError {
    Io(std::io::Error),
    CountOutOfBounds {
        read: usize,
        capacity: usize,
    },
}

impl std::fmt::Display for TranscriptReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "failed to read hex dictation output: {error}"),
            Self::CountOutOfBounds { read, capacity } => write!(
                formatter,
                "hex dictation reported {read} bytes for a {capacity}-byte buffer"
            ),
        }
    }
}

impl std::error::Error for TranscriptReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::CountOutOfBounds { .. } => None,
        }
    }
}

fn read_bounded_transcript(stdout: &mut ChildStdout) -> Result<Vec<u8>, TranscriptReadError> {
    let mut transcript = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stdout
            .read(&mut chunk)
            .map_err(TranscriptReadError::Io)?;
        if read == 0 {
            break;
        }
        let bytes = chunk
            .get(..read)
            .ok_or(TranscriptReadError::CountOutOfBounds {
                read,
                capacity: chunk.len(),
            })?;
        if transcript.len() < MAX_TRANSCRIPT_BYTES {
            let retained = bytes.len().min(MAX_TRANSCRIPT_BYTES - transcript.len());
            let retained_bytes =
                bytes
                    .get(..retained)
                    .ok_or(TranscriptReadError::CountOutOfBounds {
                        read: retained,
                        capacity: bytes.len(),
                    })?;
            transcript.extend_from_slice(retained_bytes);
        }
    }
    Ok(transcript)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn hex_exit_classification_preserves_no_speech_and_unavailable_codes() {
        assert_eq!(classify_hex_exit(Some(0)), HexExitOutcome::Success);
        assert_eq!(
            classify_hex_exit(Some(HEX_NO_SPEECH_EXIT_CODE)),
            HexExitOutcome::NoSpeech
        );
        assert_eq!(
            classify_hex_exit(Some(HEX_NOT_RUNNING_EXIT_CODE)),
            HexExitOutcome::NotRunning
        );
        assert_eq!(classify_hex_exit(Some(9)), HexExitOutcome::Failed(9));
        assert_eq!(classify_hex_exit(None), HexExitOutcome::TerminatedBySignal);
    }

    #[test]
    fn listen_loop_stopped_before_first_cycle_never_spawns_hex() {
        let stop = AtomicBool::new(true);
        let status = Mutex::new(VoiceListenerStatus::Stopped);
        let gate = new_voice_window_gate(true);
        let child_pid = Mutex::new(None);
        let result = listen_loop(
            VoiceListenerContext {
                hex_bin: Path::new("/nonexistent/prophesee-voice-test-hex"),
                stop: &stop,
                status: &status,
                window_gate: &gate,
                child_pid: &child_pid,
                wake: None,
            },
            |_| Ok("queued".to_owned()),
            |_| {},
        );
        assert_eq!(result, 0);
        assert!(stop.load(Ordering::SeqCst));
        assert_eq!(
            *status.lock().expect("voice listener status"),
            VoiceListenerStatus::Stopped
        );
    }

    #[test]
    fn voice_window_gate_wait_stops_when_stop_is_set_and_gate_wakes() {
        let gate = new_voice_window_gate(false);
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(VoiceListenerStatus::Stopped));
        let thread_gate = gate.clone();
        let thread_stop = stop.clone();
        let thread_status = status.clone();
        let handle = std::thread::spawn(move || {
            wait_for_voice_window(&thread_gate, &thread_stop, &thread_status, None)
        });
        stop.store(true, Ordering::SeqCst);
        wake_voice_listener(&gate);
        assert!(!handle.join().expect("gate wait thread"));
    }

    #[test]
    fn voice_window_gate_transitions_active_state() {
        let gate = new_voice_window_gate(false);
        assert!(!gate.is_active());
        set_voice_window_active(&gate, true);
        assert!(gate.is_active());
        set_voice_window_active(&gate, false);
        assert!(!gate.is_active());
    }

    #[test]
    fn no_speech_retry_backoff_is_bounded() {
        assert_eq!(
            no_speech_retry_delay(0),
            Duration::from_millis(NO_SPEECH_RETRY_BASE_MS)
        );
        assert_eq!(
            no_speech_retry_delay(1),
            Duration::from_millis(NO_SPEECH_RETRY_BASE_MS * 2)
        );
        assert_eq!(
            no_speech_retry_delay(100),
            Duration::from_millis(NO_SPEECH_RETRY_MAX_MS)
        );
    }

    #[test]
    fn retry_deadline_wait_reports_ready_inactive_and_stopped() {
        let gate = new_voice_window_gate(true);
        let stop = AtomicBool::new(false);
        assert_eq!(
            wait_for_retry_deadline(&gate, &stop, Instant::now()),
            RetryWaitOutcome::Ready
        );
        set_voice_window_active(&gate, false);
        assert_eq!(
            wait_for_retry_deadline(&gate, &stop, Instant::now() + Duration::from_secs(5)),
            RetryWaitOutcome::Inactive
        );
        set_voice_window_active(&gate, true);
        stop.store(true, Ordering::SeqCst);
        assert_eq!(
            wait_for_retry_deadline(&gate, &stop, Instant::now() + Duration::from_secs(5)),
            RetryWaitOutcome::Stopped
        );
    }

    #[test]
    fn status_changes_wake_the_listener_observer() {
        use std::sync::atomic::AtomicUsize;

        let status = Mutex::new(VoiceListenerStatus::Stopped);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wake_count);
        let wake: VoiceWake = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        set_status(&status, Some(&wake), VoiceListenerStatus::Listening);
        assert_eq!(wake_count.load(Ordering::SeqCst), 1);
        set_status(&status, Some(&wake), VoiceListenerStatus::Listening);
        assert_eq!(wake_count.load(Ordering::SeqCst), 1);
        set_status(&status, Some(&wake), VoiceListenerStatus::Paused);
        assert_eq!(wake_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn kill_child_in_slot_kills_the_child_process_group() {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("30");
        let mut child = spawn_in_child_process_group(&mut command).expect("spawn sleep");
        let slot = Mutex::new(Some(child.id()));
        kill_child_in_slot(&slot);
        let status = child.wait().expect("wait for sleep");
        assert!(!status.success());
    }

    #[test]
    fn execute_error_updates_listener_status_and_wakes() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicUsize;

        let directory = tempfile::tempdir().expect("tempdir");
        let hex = directory.path().join("voice-hex-fixture");
        std::fs::copy(crate::test_child_binary(), &hex).expect("copy voice fixture");
        let mut permissions = std::fs::metadata(&hex)
            .expect("voice fixture metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&hex, permissions).expect("voice fixture permissions");
        let stop = AtomicBool::new(false);
        let status = Arc::new(Mutex::new(VoiceListenerStatus::Stopped));
        let gate = new_voice_window_gate(true);
        let child_pid = Mutex::new(None);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let wake_status = Arc::clone(&status);
        let observed_statuses = Arc::clone(&observed);
        let counter = Arc::clone(&wake_count);
        let wake: VoiceWake = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            observed_statuses
                .lock()
                .expect("observed statuses")
                .push(wake_status.lock().expect("listener status").clone());
        });
        let result = listen_loop(
            VoiceListenerContext {
                hex_bin: &hex,
                stop: &stop,
                status: &status,
                window_gate: &gate,
                child_pid: &child_pid,
                wake: Some(wake),
            },
            |intent| {
                assert_eq!(intent, VoiceIntent::StartRecording);
                stop.store(true, Ordering::SeqCst);
                Err("command bridge unavailable".into())
            },
            |_| {},
        );
        assert_eq!(result, 0);
        assert!(wake_count.load(Ordering::SeqCst) >= 1);
        assert!(
            observed.lock().expect("observed statuses").iter().any(
                |status| matches!(status, VoiceListenerStatus::Failed(message) if message == "command bridge unavailable")
            ),
            "listener failure status was not surfaced"
        );
    }

    #[test]
    fn cleanup_and_signal_failures_are_reported() {
        assert_eq!(failure_message("read failed", Ok(())), "read failed");
        assert_eq!(
            failure_message(
                "read failed",
                Err("failed to stop hex dictation: missing".into())
            ),
            "read failed; failed to stop hex dictation: missing"
        );
        let error = signal_child_pid(u32::MAX).expect_err("invalid child pid must fail");
        let invalid = error.to_string();
        assert!(
            invalid.contains("invalid hex dictation child pid"),
            "{invalid}"
        );
        assert!(std::error::Error::source(&error).is_some());
    }

    fn transcript_fixture(name: &str, transcript: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("tempdir");
        let hex = directory.path().join(name);
        std::fs::write(&hex, format!("#!/bin/sh\nprintf '%s\\n' '{transcript}'\n"))
            .expect("voice fixture script");
        let mut permissions = std::fs::metadata(&hex)
            .expect("voice fixture metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&hex, permissions).expect("voice fixture permissions");
        (directory, hex)
    }

    #[test]
    fn listener_matches_whole_utterances_through_shared_core() {
        let (_directory, hex) = transcript_fixture("voice-hex-exact", "Capture, start recording!");
        let stop = AtomicBool::new(false);
        let status = Mutex::new(VoiceListenerStatus::Stopped);
        let gate = new_voice_window_gate(true);
        let child_pid = Mutex::new(None);
        let matched = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&matched);
        let result = listen_loop(
            VoiceListenerContext {
                hex_bin: &hex,
                stop: &stop,
                status: &status,
                window_gate: &gate,
                child_pid: &child_pid,
                wake: None,
            },
            |intent| {
                observed.lock().expect("matched intents").push(intent);
                stop.store(true, Ordering::SeqCst);
                Ok("queued".to_owned())
            },
            |_| panic!("exact command must not be reported unmatched"),
        );
        assert_eq!(result, 0);
        assert_eq!(
            *matched.lock().expect("matched intents"),
            vec![VoiceIntent::StartRecording]
        );
    }

    #[test]
    fn listener_rejects_extra_speech_without_executing_a_command() {
        let (_directory, hex) = transcript_fixture(
            "voice-hex-extra-speech",
            "please start recording when the sensor is ready",
        );
        let stop = AtomicBool::new(false);
        let status = Mutex::new(VoiceListenerStatus::Stopped);
        let gate = new_voice_window_gate(true);
        let child_pid = Mutex::new(None);
        let executed = Arc::new(Mutex::new(Vec::new()));
        let observed_executed = Arc::clone(&executed);
        let unmatched = Arc::new(Mutex::new(Vec::new()));
        let observed_unmatched = Arc::clone(&unmatched);
        let result = listen_loop(
            VoiceListenerContext {
                hex_bin: &hex,
                stop: &stop,
                status: &status,
                window_gate: &gate,
                child_pid: &child_pid,
                wake: None,
            },
            |intent| {
                observed_executed
                    .lock()
                    .expect("executed intents")
                    .push(intent);
                Ok("queued".to_owned())
            },
            |transcript| {
                observed_unmatched
                    .lock()
                    .expect("unmatched transcripts")
                    .push(transcript.to_owned());
                stop.store(true, Ordering::SeqCst);
            },
        );
        assert_eq!(result, 0);
        assert!(executed.lock().expect("executed intents").is_empty());
        assert_eq!(
            *unmatched.lock().expect("unmatched transcripts"),
            vec!["please start recording when the sensor is ready\n".to_owned()]
        );
    }
}
