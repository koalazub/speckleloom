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
};

const MAX_TRANSCRIPT_BYTES: usize = 1_048_576;
const HEX_NOT_RUNNING_EXIT_CODE: i32 = 3;
const HEX_NO_SPEECH_EXIT_CODE: i32 = 4;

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
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if gate.is_active() {
            return true;
        }
        set_status(status, VoiceListenerStatus::Paused);
        let mut guard = gate.lock_state();
        if *guard == VoiceWindowState::Active {
            return true;
        }
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        guard = gate
            .inner
            .changed
            .wait(guard)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if *guard == VoiceWindowState::Active {
            return true;
        }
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
    hex_bin: &Path,
    stop: &AtomicBool,
    status: &Mutex<VoiceListenerStatus>,
    window_gate: &VoiceWindowGate,
    child_pid: &Mutex<Option<u32>>,
    mut execute: F,
    mut report_unmatched: U,
) -> i32
where
    F: FnMut(VoiceIntent) -> Result<String, String>,
    U: FnMut(&str),
{
    loop {
        if stop.load(Ordering::SeqCst) {
            set_status(status, VoiceListenerStatus::Stopped);
            return 0;
        }
        if !wait_for_voice_window(window_gate, stop, status) {
            set_status(status, VoiceListenerStatus::Stopped);
            return 0;
        }
        set_status(status, VoiceListenerStatus::Listening);
        let mut hex_child = match spawn_hex_child(hex_bin) {
            Ok(child) => child,
            Err(error) => {
                set_status(
                    status,
                    VoiceListenerStatus::Failed(format!("failed to start hex dictation: {error}")),
                );
                return 1;
            }
        };
        set_child_pid(child_pid, hex_child.id());
        if stop.load(Ordering::SeqCst) {
            let _ = hex_child.kill();
            let _ = hex_child.wait();
            clear_child_pid(child_pid, hex_child.id());
            set_status(status, VoiceListenerStatus::Stopped);
            return 0;
        }
        let Some(mut hex_stdout) = hex_child.stdout.take() else {
            let _ = hex_child.kill();
            let _ = hex_child.wait();
            clear_child_pid(child_pid, hex_child.id());
            set_status(
                status,
                VoiceListenerStatus::Failed("hex dictation stdout was not piped".into()),
            );
            return 1;
        };
        let transcript_bytes = match read_bounded_transcript(&mut hex_stdout) {
            Ok(bytes) => bytes,
            Err(message) => {
                let _ = hex_child.kill();
                let _ = hex_child.wait();
                clear_child_pid(child_pid, hex_child.id());
                set_status(status, VoiceListenerStatus::Failed(message));
                return 1;
            }
        };
        let exit_status = match hex_child.wait() {
            Ok(exit_status) => exit_status,
            Err(error) => {
                clear_child_pid(child_pid, hex_child.id());
                set_status(
                    status,
                    VoiceListenerStatus::Failed(format!(
                        "failed to wait for hex dictation: {error}"
                    )),
                );
                return 1;
            }
        };
        clear_child_pid(child_pid, hex_child.id());
        if stop.load(Ordering::SeqCst) {
            set_status(status, VoiceListenerStatus::Stopped);
            return 0;
        }
        match classify_hex_exit(exit_status.code()) {
            HexExitOutcome::Success => {}
            HexExitOutcome::NoSpeech => continue,
            HexExitOutcome::NotRunning => {
                set_status(status, VoiceListenerStatus::HexUnavailable);
                return 1;
            }
            HexExitOutcome::Failed(code) => {
                set_status(
                    status,
                    VoiceListenerStatus::Failed(format!("hex dictation exited with code {code}")),
                );
                return 1;
            }
            HexExitOutcome::TerminatedBySignal => {
                set_status(
                    status,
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
        let _ = execute(intent);
    }
}

fn set_status(status: &Mutex<VoiceListenerStatus>, value: VoiceListenerStatus) {
    let mut guard = status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = value;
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
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

pub(crate) fn kill_child_in_slot(child_pid: &Mutex<Option<u32>>) {
    let pid = child_pid
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .filter(|pid| *pid > 1);
    if let Some(pid) = pid {
        let _ = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
}

fn set_child_pid(child_pid: &Mutex<Option<u32>>, pid: u32) {
    let mut guard = child_pid
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(pid);
}

fn clear_child_pid(child_pid: &Mutex<Option<u32>>, pid: u32) {
    let mut guard = child_pid
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *guard == Some(pid) {
        *guard = None;
    }
}

pub(crate) fn hex_binary() -> PathBuf {
    env::var_os("PROPHESEE_VOICE_HEX")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("hex"))
}

fn read_bounded_transcript(stdout: &mut ChildStdout) -> Result<Vec<u8>, String> {
    let mut transcript = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stdout
            .read(&mut chunk)
            .map_err(|error| format!("failed to read hex dictation output: {error}"))?;
        if read == 0 {
            break;
        }
        let bytes = &chunk[..read];
        if transcript.len() < MAX_TRANSCRIPT_BYTES {
            let retained = bytes.len().min(MAX_TRANSCRIPT_BYTES - transcript.len());
            transcript.extend_from_slice(&bytes[..retained]);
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
        let result = listen_loop(
            Path::new("/nonexistent/prophesee-voice-test-hex"),
            &stop,
            &status,
            &new_voice_window_gate(true),
            &Mutex::new(None),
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
            wait_for_voice_window(&thread_gate, &thread_stop, &thread_status)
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
    fn kill_child_in_slot_kills_the_child_process_group() {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("30");
        let mut child = spawn_in_child_process_group(&mut command).expect("spawn sleep");
        let slot = Mutex::new(Some(child.id()));
        kill_child_in_slot(&slot);
        let status = child.wait().expect("wait for sleep");
        assert!(!status.success());
    }
}
