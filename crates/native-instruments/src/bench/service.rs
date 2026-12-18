use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

use crate::bench::failure::{BenchFailure, BenchFailureTarget};
use crate::bench::mailbox::{
    BenchCommandMailbox, DisplayCommandKind, MailboxCloseGuard, MailboxClosed, SetupRequest,
};
use crate::bench::shared::{BenchControl, BenchStateOwner, WorkerStartGate};
use crate::bench::status::{BenchInstrumentTargets, BenchInstrumentsUpdate, LvdtReading};
use crate::bench::worker::{WorkerContext, WorkerInstrument, run_worker};
use crate::discovery::{BenchUsbBackend, RusbBenchUsbBackend};
use crate::instrument::{
    CapturedDisplaySettings, InstrumentDisplayState, InstrumentSetupState, now_unix_ms,
};
use crate::preset::BenchPreset;
use crate::scope::ScopeChannel;
use crate::scpi::error::InstrumentError;
use crate::scpi::link::InstrumentLink;
use crate::transport::usb::DiscoveredLink;
use std::sync::mpsc::Receiver;

enum BenchWorkerLifecycle {
    NotSpawned,
    Running(JoinHandle<()>),
    Stopped,
}

impl BenchWorkerLifecycle {
    fn is_unavailable(&self) -> bool {
        match self {
            Self::NotSpawned | Self::Stopped => true,
            Self::Running(handle) => handle.is_finished(),
        }
    }

    fn stop(&mut self) {
        match std::mem::replace(self, Self::Stopped) {
            Self::Running(handle) => {
                if handle.join().is_err() {
                    eprintln!("bench worker thread panicked during shutdown");
                }
            }
            Self::NotSpawned | Self::Stopped => {}
        }
    }
}

pub struct BenchInstruments {
    state: Arc<BenchStateOwner>,
    control: Arc<BenchControl>,
    mailbox: Arc<BenchCommandMailbox>,
    worker: BenchWorkerLifecycle,
}

fn display_after_send_failure(
    current: InstrumentDisplayState,
    message: &str,
) -> InstrumentDisplayState {
    match current {
        InstrumentDisplayState::Unknown => InstrumentDisplayState::Failed {
            message: message.to_owned(),
        },
        InstrumentDisplayState::Unreachable => InstrumentDisplayState::Unreachable,
        InstrumentDisplayState::Failed { message: existing } => {
            InstrumentDisplayState::Failed { message: existing }
        }
        InstrumentDisplayState::DarkConfirmed => InstrumentDisplayState::DarkConfirmed,
        InstrumentDisplayState::BlankedConfirmed => InstrumentDisplayState::BlankedConfirmed,
    }
}

fn worker_unavailable_failure() -> BenchFailure {
    BenchFailure::new(
        BenchFailureTarget::Bench,
        "start worker",
        "The bench instrument worker is not running.",
        "Restart Prophesee Capture, then apply the bench settings again.",
        "bench instruments worker thread is unavailable",
    )
}

fn worker_stopped_failure() -> BenchFailure {
    BenchFailure::new(
        BenchFailureTarget::Bench,
        "send command",
        "The bench instrument worker has stopped.",
        "Restart Prophesee Capture, then apply the bench settings again.",
        "bench instruments worker mailbox is closed",
    )
}

impl BenchInstruments {
    pub fn start() -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_links(None, None, true)
    }

    pub fn start_with_links(
        wavegen: Option<Box<dyn InstrumentLink>>,
        scope: Option<Box<dyn InstrumentLink>>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_links(wavegen, scope, false)
    }

    #[cfg(test)]
    pub(crate) fn start_with_links_and_backend(
        wavegen_link: Option<Box<dyn InstrumentLink>>,
        scope_link: Option<Box<dyn InstrumentLink>>,
        backend: Box<dyn BenchUsbBackend>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links(
            wavegen_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            scope_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            true,
            true,
            backend,
        )
    }

    fn new_with_links(
        wavegen_link: Option<Box<dyn InstrumentLink>>,
        scope_link: Option<Box<dyn InstrumentLink>>,
        allow_discovery: bool,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links(
            wavegen_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            scope_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            allow_discovery,
            true,
            Box::new(RusbBenchUsbBackend::new()),
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_links_paused(
        wavegen: Option<Box<dyn InstrumentLink>>,
        scope: Option<Box<dyn InstrumentLink>>,
        start_gate: Arc<WorkerStartGate>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links_gated(
            wavegen.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            scope.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            false,
            true,
            Box::new(RusbBenchUsbBackend::new()),
            Some(start_gate),
        )
    }

    pub(crate) fn new_with_discovered_links(
        wavegen_link: Option<DiscoveredLink>,
        scope_link: Option<DiscoveredLink>,
        allow_discovery: bool,
        spawn_worker: bool,
        usb: Box<dyn BenchUsbBackend>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links_gated(
            wavegen_link,
            scope_link,
            allow_discovery,
            spawn_worker,
            usb,
            None,
        )
    }

    fn new_with_discovered_links_gated(
        wavegen_link: Option<DiscoveredLink>,
        scope_link: Option<DiscoveredLink>,
        allow_discovery: bool,
        spawn_worker: bool,
        usb: Box<dyn BenchUsbBackend>,
        start_gate: Option<Arc<WorkerStartGate>>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        let wavegen_present = wavegen_link.is_some();
        let scope_present = scope_link.is_some();
        let initial = BenchInstrumentsUpdate {
            wavegen_display: if wavegen_present {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            scope_display: if scope_present {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            display_generation: 0,
            wavegen_setup: InstrumentSetupState::Idle,
            scope_setup: InstrumentSetupState::Idle,
            setup_generation: 0,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
            wavegen_snapshot: None,
            scope_snapshot: None,
            lvdt: LvdtReading::Unknown,
            lvdt_channel: ScopeChannel::default(),
            updated_unix_ms: now_unix_ms(),
            captured: CapturedDisplaySettings::default(),
        };
        let (state, update_receiver) = BenchStateOwner::new(initial);
        let mailbox = Arc::new(BenchCommandMailbox::new());
        let control = Arc::new(BenchControl::new(start_gate));
        let wavegen_worker = WorkerInstrument::from_discovered(wavegen_link);
        let scope_worker = WorkerInstrument::from_discovered(scope_link);
        let worker = if spawn_worker {
            let worker_state = Arc::clone(&state);
            let worker_mailbox = Arc::clone(&mailbox);
            let worker_control = Arc::clone(&control);
            thread::Builder::new()
                .name("native-instruments".into())
                .spawn(move || {
                    let _close_guard = MailboxCloseGuard {
                        mailbox: Arc::clone(&worker_mailbox),
                    };
                    run_worker(WorkerContext {
                        usb,
                        wavegen: wavegen_worker,
                        scope: scope_worker,
                        allow_discovery,
                        mailbox: worker_mailbox,
                        state: worker_state,
                        control: worker_control,
                    })
                })
                .ok()
                .map(BenchWorkerLifecycle::Running)
                .unwrap_or(BenchWorkerLifecycle::NotSpawned)
        } else {
            BenchWorkerLifecycle::NotSpawned
        };
        if matches!(worker, BenchWorkerLifecycle::NotSpawned) {
            mailbox.close();
            let failure = worker_unavailable_failure();
            failure.log();
            let message = failure.user_message();
            state.update_current(|current| {
                if wavegen_present {
                    current.wavegen_display = InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
                if scope_present {
                    current.scope_display = InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
            });
        }
        (
            Self {
                state,
                control,
                mailbox,
                worker,
            },
            update_receiver,
        )
    }

    pub fn state(&self) -> BenchInstrumentsUpdate {
        self.state.snapshot()
    }

    fn record_send_failure(&self, message: &str) {
        self.state.update_current(|current| {
            current.wavegen_display =
                display_after_send_failure(current.wavegen_display.clone(), message);
            current.scope_display =
                display_after_send_failure(current.scope_display.clone(), message);
        });
    }

    fn worker_unavailable_message(&self) -> Option<String> {
        if self.worker.is_unavailable() {
            Some(worker_unavailable_failure().user_message())
        } else {
            None
        }
    }

    fn worker_stopped_error(_closed: MailboxClosed) -> InstrumentError {
        InstrumentError::WorkerUnavailable {
            message: worker_stopped_failure().user_message(),
        }
    }

    fn ensure_worker_available(&self) -> Result<(), InstrumentError> {
        if let Some(message) = self.worker_unavailable_message() {
            return Err(InstrumentError::WorkerUnavailable { message });
        }
        Ok(())
    }

    fn enqueue_display_command(&self, kind: DisplayCommandKind) -> Result<u64, InstrumentError> {
        if let Some(message) = self.worker_unavailable_message() {
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        }
        match self.mailbox.enqueue_display(kind) {
            Ok(generation) => Ok(generation),
            Err(closed) => {
                let error = Self::worker_stopped_error(closed);
                self.record_send_failure(&error.to_string());
                Err(error)
            }
        }
    }

    pub fn set_displays_off(&self) -> Result<u64, InstrumentError> {
        self.enqueue_display_command(DisplayCommandKind::Off)
    }

    pub fn set_displays_on(&self) -> Result<u64, InstrumentError> {
        self.enqueue_display_command(DisplayCommandKind::On)
    }

    pub fn cancel_arm_through(&self, generation: u64) {
        self.control.cancel_arm_through(generation);
    }

    pub fn cancel_all_pending_arms(&self) {
        let latest_issued = self.mailbox.latest_setup_generation();
        if latest_issued > 0 {
            self.cancel_arm_through(latest_issued);
        }
    }

    pub fn query_state(&self) -> Result<(), InstrumentError> {
        self.ensure_worker_available()?;
        self.mailbox
            .enqueue_query()
            .map_err(Self::worker_stopped_error)
    }

    pub fn measure_lvdt(&self, channel: ScopeChannel) -> Result<(), InstrumentError> {
        self.ensure_worker_available()?;
        self.mailbox
            .enqueue_lvdt(channel)
            .map_err(Self::worker_stopped_error)
    }

    pub fn seed_captures(&self, captured: CapturedDisplaySettings) -> Result<(), InstrumentError> {
        self.ensure_worker_available()?;
        self.mailbox
            .enqueue_seed(captured)
            .map_err(Self::worker_stopped_error)
    }

    pub fn stage_setup(
        &self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<u64, InstrumentError> {
        if targets.includes_wavegen() {
            preset
                .wavegen
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        if targets.includes_scope() {
            preset
                .scope
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        self.ensure_worker_available()?;
        self.mailbox
            .enqueue_setup(SetupRequest::Stage { targets, preset })
            .map_err(Self::worker_stopped_error)
    }

    pub fn arm_for_recording(
        &self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<u64, InstrumentError> {
        if targets.includes_wavegen() {
            preset
                .wavegen
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        if targets.includes_scope() {
            preset
                .scope
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        self.ensure_worker_available()?;
        self.mailbox
            .enqueue_setup(SetupRequest::ArmForRecording { targets, preset })
            .map_err(Self::worker_stopped_error)
    }

    fn stop_worker(&mut self) {
        self.control.request_stop();
        self.mailbox.close();
        self.worker.stop();
    }

    pub fn shutdown(&mut self) {
        self.stop_worker();
    }
}

impl Drop for BenchInstruments {
    fn drop(&mut self) {
        self.stop_worker();
    }
}
