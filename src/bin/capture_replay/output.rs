use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{Arc, Condvar, Mutex, mpsc::SyncSender},
    thread,
};

use super::transport::ControlEvent;

const OUTPUT_QUEUE_LIMIT: usize = 64;

#[derive(Clone)]
pub(super) struct OutputBus {
    shared: Arc<OutputShared>,
    wake: SyncSender<ControlEvent>,
}

struct OutputShared {
    state: Mutex<OutputState>,
    changed: Condvar,
}

struct OutputState {
    control: VecDeque<Vec<u8>>,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    closed: bool,
    failed: Option<String>,
    dropped_frames: u64,
}

impl OutputBus {
    pub(super) fn start(
        wake: SyncSender<ControlEvent>,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        Self::start_with(wake, io::stdout())
    }

    pub(super) fn start_with<W: Write + Send + 'static>(
        wake: SyncSender<ControlEvent>,
        writer: W,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        let shared = Arc::new(OutputShared {
            state: Mutex::new(OutputState {
                control: VecDeque::new(),
                frame: None,
                piezo: None,
                closed: false,
                failed: None,
                dropped_frames: 0,
            }),
            changed: Condvar::new(),
        });
        let bus = Self {
            shared: Arc::clone(&shared),
            wake: wake.clone(),
        };
        let thread = thread::Builder::new()
            .name("replay-output-writer".to_owned())
            .spawn(move || output_writer(shared, writer, wake))
            .map_err(|error| format!("cannot start replay output writer: {error}"))?;
        Ok((bus, thread))
    }

    pub(super) fn wake(&self) -> SyncSender<ControlEvent> {
        self.wake.clone()
    }

    pub(super) fn send_control(&self, packet: &[u8]) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.control.len() >= OUTPUT_QUEUE_LIMIT {
            return Err("protocol control output queue is full".to_owned());
        }
        state.control.push_back(packet.to_vec());
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_frame(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.frame.is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
        state.frame = Some(packet);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_piezo(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        state.piezo = Some(packet);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn discard_frame(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.frame.take().is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
    }

    pub(super) fn close(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        self.shared.changed.notify_one();
    }

    pub(super) fn failed(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failed
            .clone()
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dropped_frames
    }
}

impl Drop for OutputBus {
    fn drop(&mut self) {
        if Arc::strong_count(&self.shared) == 1 {
            self.close();
        }
    }
}

fn output_writer<W: Write>(
    shared: Arc<OutputShared>,
    mut output: W,
    wake: SyncSender<ControlEvent>,
) {
    loop {
        let packet = {
            let mut state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if let Some(packet) = state.control.pop_front() {
                    break Some(packet);
                }
                if let Some(packet) = state.frame.take() {
                    break Some(packet);
                }
                if let Some(packet) = state.piezo.take() {
                    break Some(packet);
                }
                if state.closed {
                    break None;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        let Some(packet) = packet else {
            return;
        };
        if let Err(error) = output.write_all(&packet).and_then(|_| output.flush()) {
            let failure = format!("protocol output failed: {error}");
            {
                let mut state = shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.failed = Some(failure.clone());
                state.closed = true;
                shared.changed.notify_all();
            }
            let _ = wake.send(ControlEvent::OutputFailed(failure));
            return;
        }
    }
}
