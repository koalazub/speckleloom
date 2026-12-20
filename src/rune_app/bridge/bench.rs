use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
#[cfg(test)]
use std::time::Duration;

use app_service_core::HardwarePresence;
use native_instruments::{
    AttributeId, BenchInstrumentTargets, BenchInstruments, BenchInstrumentsUpdate, BenchPreset,
    InstrumentDisplayState, InstrumentError, InstrumentSetupState, InstrumentSnapshot,
    InstrumentValue, ScopeChannel, WavegenAttribute,
};

use super::wake::{WakeNotify, lock_unpoisoned};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BenchConfig {
    pub targets: BenchInstrumentTargets,
    pub preset: BenchPreset,
}

impl BenchConfig {
    fn matches_targets_and_preset(self, other: Self) -> bool {
        if self.targets != other.targets {
            return false;
        }
        let wavegen_matches = !self.targets.includes_wavegen()
            || (self.preset.wavegen.waveform == other.preset.wavegen.waveform
                && self.preset.wavegen.sync == other.preset.wavegen.sync
                && approx(
                    self.preset.wavegen.frequency_hz,
                    other.preset.wavegen.frequency_hz,
                )
                && approx(
                    self.preset.wavegen.amplitude_vpp,
                    other.preset.wavegen.amplitude_vpp,
                )
                && approx(self.preset.wavegen.offset_v, other.preset.wavegen.offset_v)
                && approx(
                    self.preset.wavegen.phase_deg,
                    other.preset.wavegen.phase_deg,
                ));
        let scope_matches = !self.targets.includes_scope()
            || (approx(
                self.preset.scope.ch4_scale_v_per_div,
                other.preset.scope.ch4_scale_v_per_div,
            ) && approx(
                self.preset.scope.timebase_scale_s_per_div,
                other.preset.scope.timebase_scale_s_per_div,
            ));
        wavegen_matches && scope_matches
    }

    pub(crate) fn validate(self) -> Result<(), InstrumentError> {
        if self.targets.includes_wavegen() {
            self.preset
                .wavegen
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        if self.targets.includes_scope() {
            self.preset
                .scope
                .validate()
                .map_err(|message| InstrumentError::InvalidPreset { message })?;
        }
        Ok(())
    }
}

fn approx(left: f64, right: f64) -> bool {
    left.is_finite() && right.is_finite() && (left - right).abs() <= 1e-9
}

fn unavailable(message: impl Into<String>) -> InstrumentError {
    InstrumentError::WorkerUnavailable {
        message: message.into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BenchPresenceSnapshot {
    pub waveform_generator: HardwarePresence,
    pub oscilloscope: HardwarePresence,
    pub display: HardwarePresence,
}

#[derive(Debug, thiserror::Error)]
enum BenchRelayError {
    #[error("Could not start the bench update relay: {source}")]
    Spawn {
        #[source]
        source: std::io::Error,
    },
}

#[derive(Default)]
struct RelayState {
    latest: Option<BenchInstrumentsUpdate>,
    published: u64,
}

struct RelayShared {
    state: Mutex<RelayState>,
    changed: Condvar,
}

impl RelayShared {
    fn new() -> Self {
        Self {
            state: Mutex::new(RelayState::default()),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, RelayState> {
        lock_unpoisoned(&self.state)
    }

    fn publish(&self, update: BenchInstrumentsUpdate) {
        {
            let mut state = self.lock();
            state.latest = Some(update);
            state.published = state.published.saturating_add(1);
        }
        self.changed.notify_all();
    }

    fn take_latest(&self) -> Option<BenchInstrumentsUpdate> {
        self.lock().latest.take()
    }

    #[cfg(test)]
    fn published(&self) -> u64 {
        self.lock().published
    }

    #[cfg(test)]
    fn wait_published_after(&self, after: u64, timeout: Duration) -> Result<u64, String> {
        let mut state = self.lock();
        if state.published > after {
            return Ok(state.published);
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err("timed out waiting for a bench instrument update".to_owned());
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next, wait) = match self.changed.wait_timeout(state, remaining) {
                Ok(result) => result,
                Err(poisoned) => poisoned.into_inner(),
            };
            state = next;
            if state.published > after {
                return Ok(state.published);
            }
            if wait.timed_out() {
                return Err("timed out waiting for a bench instrument update".to_owned());
            }
        }
    }
}

struct BenchSession {
    instruments: Option<BenchInstruments>,
    shared: Arc<RelayShared>,
    relay: Option<JoinHandle<()>>,
}

impl BenchSession {
    fn start(
        instruments: BenchInstruments,
        receiver: Receiver<BenchInstrumentsUpdate>,
        wake: Arc<WakeNotify>,
    ) -> Result<Self, BenchRelayError> {
        let shared = Arc::new(RelayShared::new());
        let relay_shared = Arc::clone(&shared);
        let relay = match thread::Builder::new()
            .name("rune-bench-updates".to_owned())
            .spawn(move || {
                while let Ok(update) = receiver.recv() {
                    relay_shared.publish(update);
                    wake.wake();
                }
            }) {
            Ok(handle) => handle,
            Err(source) => return Err(BenchRelayError::Spawn { source }),
        };
        Ok(Self {
            instruments: Some(instruments),
            shared,
            relay: Some(relay),
        })
    }

    fn instruments(&self) -> Option<&BenchInstruments> {
        self.instruments.as_ref()
    }

    fn stop(&mut self) {
        if let Some(mut instruments) = self.instruments.take() {
            instruments.shutdown();
        }
        if let Some(relay) = self.relay.take()
            && relay.thread().id() != thread::current().id()
            && relay.join().is_err()
        {
            eprintln!("bench update relay thread panicked during shutdown");
        }
    }
}

impl Drop for BenchSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingStage {
    config: BenchConfig,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingArm {
    config: BenchConfig,
    generation: u64,
}

pub(crate) struct BenchController {
    wake: Arc<WakeNotify>,
    session: Option<BenchSession>,
    update: BenchInstrumentsUpdate,
    revision: u64,
    desired: Option<BenchConfig>,
    pending_stage: Option<PendingStage>,
    pending_arm: Option<PendingArm>,
    last_error: Option<String>,
    start_error: Option<String>,
    shutdown_thread: Option<JoinHandle<()>>,
    shutdown_complete: bool,
    allow_real_start: bool,
}

impl BenchController {
    pub(crate) fn new(wake: Arc<WakeNotify>) -> Self {
        Self {
            wake,
            session: None,
            update: BenchInstrumentsUpdate::default(),
            revision: 0,
            desired: None,
            pending_stage: None,
            pending_arm: None,
            last_error: None,
            start_error: None,
            shutdown_thread: None,
            shutdown_complete: false,
            // Headless tests install deterministic instrument links instead of
            // opening real USB instruments behind the test process.
            allow_real_start: !cfg!(test),
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn update(&self) -> &BenchInstrumentsUpdate {
        &self.update
    }

    pub(crate) fn desired_config(&self) -> Option<BenchConfig> {
        self.desired
    }

    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref().or(self.start_error.as_deref())
    }

    pub(crate) fn has_session(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.instruments().is_some())
    }

    fn clear_error(&mut self) {
        self.last_error = None;
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.last_error = Some(message.into());
    }

    pub(crate) fn ensure_started(&mut self) -> bool {
        if self.session.is_some() {
            return true;
        }
        if !self.allow_real_start {
            return false;
        }
        let (instruments, receiver) = BenchInstruments::start();
        match BenchSession::start(instruments, receiver, Arc::clone(&self.wake)) {
            Ok(session) => {
                self.session = Some(session);
                self.start_error = None;
                true
            }
            Err(error) => {
                let message = error.to_string();
                self.start_error = Some(message.clone());
                self.set_error(message);
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn install_test_links(
        &mut self,
        wavegen: Option<Box<dyn native_instruments::InstrumentLink>>,
        scope: Option<Box<dyn native_instruments::InstrumentLink>>,
    ) -> Result<(), String> {
        if self.session.is_some() {
            return Err("a bench instrument session is already installed".to_owned());
        }
        let (instruments, receiver) = BenchInstruments::start_with_links(wavegen, scope);
        self.install_test_session(instruments, receiver)
    }

    #[cfg(test)]
    pub(crate) fn install_test_session(
        &mut self,
        instruments: BenchInstruments,
        receiver: Receiver<BenchInstrumentsUpdate>,
    ) -> Result<(), String> {
        let session = match BenchSession::start(instruments, receiver, Arc::clone(&self.wake)) {
            Ok(session) => session,
            Err(error) => return Err(error.to_string()),
        };
        self.session = Some(session);
        self.start_error = None;
        if let Some(desired) = self.desired {
            self.stage_desired_now(desired)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn published_sequence(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.shared.published())
    }

    #[cfg(test)]
    pub(crate) fn wait_published_after(
        &self,
        after: u64,
        timeout: Duration,
    ) -> Result<u64, String> {
        match self.session.as_ref() {
            Some(session) => session.shared.wait_published_after(after, timeout),
            None => Err("no bench instrument session is installed".to_owned()),
        }
    }

    pub(crate) fn poll_update(&mut self) -> Option<BenchInstrumentsUpdate> {
        let update = self.session.as_ref()?.shared.take_latest()?;
        self.update = update.clone();
        self.revision = self.revision.saturating_add(1);
        Some(update)
    }

    fn stage_desired_now(&mut self, config: BenchConfig) -> Result<bool, InstrumentError> {
        if config.targets.is_empty() {
            self.pending_stage = None;
            return Ok(false);
        }
        if let Err(error) = config.validate() {
            self.set_error(error.to_string());
            return Err(error);
        }
        let Some(session) = self.session.as_ref() else {
            return Ok(false);
        };
        let Some(instruments) = session.instruments() else {
            return Ok(false);
        };
        match instruments.stage_setup(config.targets, config.preset) {
            Ok(generation) => {
                self.pending_stage = Some(PendingStage { config, generation });
                self.clear_error();
                Ok(true)
            }
            Err(error) => {
                self.pending_stage = None;
                self.set_error(error.to_string());
                Err(error)
            }
        }
    }

    pub(crate) fn sync_desired(
        &mut self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> bool {
        let next = (!targets.is_empty()).then_some(BenchConfig { targets, preset });
        if self.desired == next {
            return false;
        }
        self.desired = next;
        let Some(config) = next else {
            self.pending_stage = None;
            self.clear_error();
            return true;
        };
        if let Err(error) = self.stage_desired_now(config) {
            self.last_error = Some(error.to_string());
        }
        true
    }

    pub(crate) fn set_desired_for_arm(
        &mut self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) {
        self.desired = (!targets.is_empty()).then_some(BenchConfig { targets, preset });
    }

    pub(crate) fn apply_targets(
        &mut self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<bool, InstrumentError> {
        if targets.is_empty() {
            self.desired = None;
            self.pending_stage = None;
            self.clear_error();
            return Ok(true);
        }
        if !self.ensure_started() && self.session.is_none() {
            self.desired = Some(BenchConfig { targets, preset });
            return Ok(false);
        }
        let config = BenchConfig { targets, preset };
        if let Err(error) = config.validate() {
            self.set_error(error.to_string());
            return Err(error);
        }
        self.desired = Some(config);
        self.stage_desired_now(config)
    }

    pub(crate) fn recheck(&mut self) -> Result<bool, InstrumentError> {
        let started = self.ensure_started();
        if self.session.is_none() {
            return Ok(started);
        }
        if let Some(instruments) = self.session.as_ref().and_then(BenchSession::instruments)
            && let Err(error) = instruments.query_state()
        {
            self.set_error(error.to_string());
            return Err(error);
        }
        let Some(config) = self.desired else {
            return Ok(true);
        };
        if self.config_healthy(config) {
            return Ok(true);
        }
        self.stage_desired_now(config)?;
        Ok(true)
    }

    fn config_healthy(&self, config: BenchConfig) -> bool {
        let update = &self.update;
        if update.applied_targets != config.targets {
            return false;
        }
        let preset_matches = update.applied_preset.is_some_and(|applied| {
            BenchConfig {
                targets: config.targets,
                preset: applied,
            }
            .matches_targets_and_preset(config)
        });
        if !preset_matches {
            return false;
        }
        let wavegen_ok = !config.targets.includes_wavegen()
            || matches!(
                update.wavegen_setup,
                InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. }
            );
        let scope_ok = !config.targets.includes_scope()
            || matches!(
                update.scope_setup,
                InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. }
            );
        wavegen_ok && scope_ok
    }

    pub(crate) fn applying_targets(&self) -> Option<BenchInstrumentTargets> {
        let pending = self.pending_stage?;
        (self.update.setup_generation < pending.generation).then_some(pending.config.targets)
    }

    pub(crate) fn darken_displays(&mut self) -> Result<u64, InstrumentError> {
        if !self.ensure_started() && self.session.is_none() {
            return Err(unavailable(
                "The bench instruments are unavailable; check their USB connections and retry.",
            ));
        }
        let instruments = self
            .session
            .as_ref()
            .and_then(BenchSession::instruments)
            .ok_or_else(|| unavailable("The bench instruments are not running."))?;
        instruments.set_displays_off().inspect_err(|error| {
            self.last_error = Some(error.to_string());
        })
    }

    pub(crate) fn restore_displays(&mut self) -> Result<Option<u64>, InstrumentError> {
        let Some(instruments) = self.session.as_ref().and_then(BenchSession::instruments) else {
            return Ok(None);
        };
        instruments
            .set_displays_on()
            .map(Some)
            .inspect_err(|error| {
                self.set_error(error.to_string());
            })
    }

    pub(crate) fn arm_for_recording(
        &mut self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<u64, InstrumentError> {
        if targets.is_empty() {
            return Ok(0);
        }
        let config = BenchConfig { targets, preset };
        config.validate()?;
        if !self.ensure_started() && self.session.is_none() {
            return Err(unavailable(
                "The bench instruments are unavailable; check their USB connections and retry.",
            ));
        }
        let instruments = self
            .session
            .as_ref()
            .and_then(BenchSession::instruments)
            .ok_or_else(|| unavailable("The bench instruments are not running."))?;
        match instruments.arm_for_recording(targets, preset) {
            Ok(generation) => {
                self.pending_arm = Some(PendingArm { config, generation });
                self.clear_error();
                Ok(generation)
            }
            Err(error) => {
                self.set_error(error.to_string());
                Err(error)
            }
        }
    }

    pub(crate) fn finish_preparation_arm(&mut self) {
        self.pending_arm = None;
    }

    pub(crate) fn fence_arm(&mut self) -> Result<bool, InstrumentError> {
        let Some(session) = self.session.as_ref() else {
            self.pending_arm = None;
            return Ok(false);
        };
        let Some(instruments) = session.instruments() else {
            self.pending_arm = None;
            return Ok(false);
        };
        instruments.cancel_all_pending_arms();
        let should_stage = self.pending_arm.is_some()
            || matches!(
                self.update.wavegen_setup,
                InstrumentSetupState::Armed { .. }
            );
        let config = self.pending_arm.map(|pending| pending.config);
        self.pending_arm = None;
        if !should_stage {
            return Ok(false);
        }
        let Some(config) = config else {
            return Ok(false);
        };
        instruments
            .stage_setup(config.targets, config.preset)
            .inspect_err(|error| {
                self.set_error(error.to_string());
            })
            .map(|_| true)
    }

    pub(crate) fn measure_lvdt(&mut self, channel: ScopeChannel) -> Result<(), InstrumentError> {
        let instruments = self
            .session
            .as_ref()
            .and_then(BenchSession::instruments)
            .ok_or_else(|| unavailable("The bench instruments are not running."))?;
        instruments.measure_lvdt(channel).inspect_err(|error| {
            self.last_error = Some(error.to_string());
        })
    }

    pub(crate) fn output_on(&self) -> Option<bool> {
        let snapshot = self.update.wavegen_snapshot.as_ref()?;
        match snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)) {
            Some(InstrumentValue::Bool(value)) => Some(*value),
            _ => None,
        }
    }

    fn instrument_presence(
        display: &InstrumentDisplayState,
        snapshot: &Option<InstrumentSnapshot>,
    ) -> HardwarePresence {
        match display {
            InstrumentDisplayState::Unreachable => HardwarePresence::Absent,
            InstrumentDisplayState::Unknown => {
                if snapshot.is_some() {
                    HardwarePresence::Available
                } else {
                    HardwarePresence::Unknown
                }
            }
            InstrumentDisplayState::Failed { .. } => {
                if snapshot.is_some() {
                    HardwarePresence::Available
                } else {
                    HardwarePresence::Absent
                }
            }
            InstrumentDisplayState::DarkConfirmed | InstrumentDisplayState::BlankedConfirmed => {
                HardwarePresence::Available
            }
        }
    }

    pub(crate) fn presence(&self) -> Option<BenchPresenceSnapshot> {
        if self.session.is_none() && self.start_error.is_none() {
            return None;
        }
        if self.start_error.is_some() {
            return Some(BenchPresenceSnapshot {
                waveform_generator: HardwarePresence::Absent,
                oscilloscope: HardwarePresence::Absent,
                display: HardwarePresence::Absent,
            });
        }
        let wavegen =
            Self::instrument_presence(&self.update.wavegen_display, &self.update.wavegen_snapshot);
        let scope =
            Self::instrument_presence(&self.update.scope_display, &self.update.scope_snapshot);
        let display = match (wavegen, scope) {
            (HardwarePresence::Absent, _) | (_, HardwarePresence::Absent) => {
                HardwarePresence::Absent
            }
            (HardwarePresence::Available, HardwarePresence::Available) => {
                HardwarePresence::Available
            }
            _ => HardwarePresence::Unknown,
        };
        Some(BenchPresenceSnapshot {
            waveform_generator: wavegen,
            oscilloscope: scope,
            display,
        })
    }

    pub(crate) fn shutdown(&mut self) {
        let Some(mut session) = self.session.take() else {
            self.shutdown_complete = true;
            return;
        };
        self.pending_stage = None;
        self.pending_arm = None;
        let wake = Arc::clone(&self.wake);
        match thread::Builder::new()
            .name("rune-bench-shutdown".to_owned())
            .spawn(move || {
                session.stop();
                wake.wake();
            }) {
            Ok(handle) => self.shutdown_thread = Some(handle),
            Err(error) => {
                eprintln!("could not spawn bench shutdown thread: {error}");
                self.shutdown_complete = true;
            }
        }
    }

    pub(crate) fn poll_shutdown(&mut self) -> bool {
        if self.shutdown_complete {
            return true;
        }
        let Some(handle) = self.shutdown_thread.as_ref() else {
            self.shutdown_complete = true;
            return true;
        };
        if !handle.is_finished() {
            return false;
        }
        let handle = self.shutdown_thread.take();
        if let Some(handle) = handle
            && handle.join().is_err()
        {
            eprintln!("bench shutdown thread panicked");
        }
        self.shutdown_complete = true;
        true
    }

    pub(crate) fn is_shutdown_settled(&mut self) -> bool {
        self.poll_shutdown()
    }
}

impl Drop for BenchController {
    fn drop(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.stop();
        }
        if let Some(handle) = self.shutdown_thread.take()
            && handle.is_finished()
            && handle.join().is_err()
        {
            eprintln!("bench shutdown thread panicked during drop");
        }
    }
}
