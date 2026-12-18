use std::fmt::{Display, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};

use app_service_core::{HardwareDomain, HardwareObservation, HardwarePresence};
use native_camera::CameraCatalog;

use super::wake::{WakeNotify, lock_unpoisoned, wait_unpoisoned};

pub const MAX_DISCOVERY_CANDIDATES: usize = 64;
const AUTO_CONNECT_MIN_RETRY_SECONDS: f64 = 1.0;
const AUTO_CONNECT_MAX_RETRY_SECONDS: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraUsbSpeed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl CameraUsbSpeed {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Low => "low",
            Self::Full => "full",
            Self::High => "high",
            Self::Super => "super",
            Self::SuperPlus => "super_plus",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CameraSelector {
    Serial(String),
    UsbLocation { bus_number: u8, address: u8 },
}

impl CameraSelector {
    pub fn label(&self) -> String {
        match self {
            Self::Serial(serial) => format!("serial {serial}"),
            Self::UsbLocation {
                bus_number,
                address,
            } => format!("bus {bus_number} address {address}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraCandidate {
    pub display_name: String,
    pub serial: Option<String>,
    pub bus_number: u8,
    pub address: u8,
    pub speed: CameraUsbSpeed,
    pub supported: bool,
    pub provider: String,
    pub model: String,
}

impl CameraCandidate {
    pub fn selector(&self) -> CameraSelector {
        match self.serial.as_ref().filter(|serial| !serial.is_empty()) {
            Some(serial) => CameraSelector::Serial(serial.clone()),
            None => CameraSelector::UsbLocation {
                bus_number: self.bus_number,
                address: self.address,
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CameraDiscoveryStatus {
    #[default]
    Unknown,
    Searching,
    Detected(Vec<CameraCandidate>),
    NotFound,
    Failed(String),
}

impl CameraDiscoveryStatus {
    pub fn supported_count(&self) -> usize {
        match self {
            Self::Detected(candidates) => candidates
                .iter()
                .filter(|candidate| candidate.supported)
                .count(),
            _ => 0,
        }
    }

    pub fn detected(&self) -> &[CameraCandidate] {
        match self {
            Self::Detected(candidates) => candidates,
            _ => &[],
        }
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Searching => "searching",
            Self::Detected(_) => "detected",
            Self::NotFound => "not_found",
            Self::Failed(_) => "failed",
        }
    }

    pub const fn is_searching(&self) -> bool {
        matches!(self, Self::Searching)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryAmbiguity {
    pub generation: u64,
    pub candidates: Vec<CameraCandidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoConnectFailureClass {
    Transient,
    Unavailable,
    Ambiguous,
    PermissionDenied,
    Unsupported,
}

impl AutoConnectFailureClass {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Unavailable => "unavailable",
            Self::Ambiguous => "ambiguous",
            Self::PermissionDenied => "permission_denied",
            Self::Unsupported => "unsupported",
        }
    }

    pub const fn retryable(self) -> bool {
        matches!(self, Self::Transient | Self::Unavailable)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraDiscoverySnapshot {
    pub generation: u64,
    pub revision: u64,
    pub status: CameraDiscoveryStatus,
    pub active_identity: Option<CameraSelector>,
    pub ambiguity: Option<DiscoveryAmbiguity>,
    pub stale_results: u64,
    pub auto_connect_generation: u64,
    pub failure_class: Option<AutoConnectFailureClass>,
    pub retry_attempt: u32,
    pub retry_deadline_clock: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CameraDiscoveryCore {
    snapshot: CameraDiscoverySnapshot,
    captured_observation: HardwareObservation,
}

impl Default for CameraDiscoveryCore {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraDiscoveryCore {
    pub fn new() -> Self {
        Self {
            snapshot: CameraDiscoverySnapshot::default(),
            captured_observation: HardwareObservation::default(),
        }
    }

    pub fn snapshot(&self) -> &CameraDiscoverySnapshot {
        &self.snapshot
    }

    pub fn revision(&self) -> u64 {
        self.snapshot.revision
    }

    fn bump(&mut self) {
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1).max(1);
    }

    fn next_generation(&mut self) -> u64 {
        self.snapshot.generation = self.snapshot.generation.wrapping_add(1).max(1);
        self.snapshot.generation
    }

    pub fn begin_search(&mut self) -> u64 {
        let generation = self.next_generation();
        self.snapshot.status = CameraDiscoveryStatus::Searching;
        self.snapshot.ambiguity = None;
        self.bump();
        generation
    }

    pub fn accept_result(
        &mut self,
        generation: u64,
        result: Result<Vec<CameraCandidate>, String>,
    ) -> bool {
        if generation != self.snapshot.generation {
            self.snapshot.stale_results = self.snapshot.stale_results.saturating_add(1);
            return false;
        }
        let status = match result {
            Ok(candidates) => {
                let mut collapsed: Vec<CameraCandidate> = Vec::new();
                for candidate in candidates {
                    if collapsed.len() >= MAX_DISCOVERY_CANDIDATES {
                        break;
                    }
                    let selector = candidate.selector();
                    if collapsed
                        .iter()
                        .any(|existing| existing.selector() == selector)
                    {
                        continue;
                    }
                    collapsed.push(candidate);
                }
                if collapsed.is_empty() {
                    CameraDiscoveryStatus::NotFound
                } else {
                    CameraDiscoveryStatus::Detected(collapsed)
                }
            }
            Err(message) => CameraDiscoveryStatus::Failed(message),
        };
        self.snapshot.status = status;
        self.snapshot.ambiguity = None;
        self.bump();
        true
    }

    pub fn cancel_search(&mut self) -> bool {
        let searching = matches!(&self.snapshot.status, CameraDiscoveryStatus::Searching);
        let ambiguous = self.snapshot.ambiguity.take().is_some();
        if !searching && !ambiguous {
            return false;
        }
        self.next_generation();
        if searching {
            self.snapshot.status = CameraDiscoveryStatus::Unknown;
        }
        self.bump();
        true
    }

    pub fn request_manual_connect(
        &mut self,
        selector: Option<CameraSelector>,
    ) -> Result<CameraCandidate, DiscoveryError> {
        let candidates = match &self.snapshot.status {
            CameraDiscoveryStatus::Detected(candidates) => candidates.clone(),
            _ => return Err(DiscoveryError::NotDetected),
        };
        let Some(selector) = selector else {
            let supported: Vec<CameraCandidate> = candidates
                .into_iter()
                .filter(|candidate| candidate.supported)
                .collect();
            return match supported.len() {
                0 => Err(DiscoveryError::NotFound { selector: None }),
                1 => {
                    let candidate = supported
                        .first()
                        .cloned()
                        .ok_or(DiscoveryError::NotFound { selector: None })?;
                    let candidate_selector = candidate.selector();
                    self.select_candidate(&candidate_selector);
                    Ok(candidate)
                }
                _ => {
                    let generation = self.snapshot.generation;
                    self.snapshot.ambiguity = Some(DiscoveryAmbiguity {
                        generation,
                        candidates: supported.clone(),
                    });
                    self.bump();
                    Err(DiscoveryError::Ambiguous {
                        candidates: supported,
                    })
                }
            };
        };
        let candidate = candidates
            .into_iter()
            .find(|candidate| candidate.selector() == selector && candidate.supported)
            .ok_or_else(|| DiscoveryError::NotFound {
                selector: Some(selector.clone()),
            })?;
        self.select_candidate(&selector);
        Ok(candidate)
    }

    fn select_candidate(&mut self, selector: &CameraSelector) {
        self.snapshot.active_identity = Some(selector.clone());
        self.snapshot.ambiguity = None;
        self.snapshot.failure_class = None;
        self.snapshot.retry_deadline_clock = None;
        self.snapshot.retry_attempt = 0;
        self.snapshot.auto_connect_generation =
            self.snapshot.auto_connect_generation.wrapping_add(1).max(1);
        self.bump();
    }

    pub fn resolve_ambiguity(
        &mut self,
        generation: u64,
        selector: CameraSelector,
    ) -> Result<CameraCandidate, DiscoveryError> {
        if generation != self.snapshot.generation {
            return Err(DiscoveryError::StaleGeneration {
                current: self.snapshot.generation,
                requested: generation,
            });
        }
        self.request_manual_connect(Some(selector))
    }

    pub fn hardware_presence(&self) -> HardwarePresence {
        if self.snapshot.ambiguity.is_some() {
            return HardwarePresence::Ambiguous;
        }
        match &self.snapshot.status {
            CameraDiscoveryStatus::Detected(candidates)
                if candidates.iter().any(|candidate| candidate.supported) =>
            {
                HardwarePresence::Available
            }
            CameraDiscoveryStatus::Detected(_) | CameraDiscoveryStatus::NotFound => {
                HardwarePresence::Absent
            }
            CameraDiscoveryStatus::Unknown
            | CameraDiscoveryStatus::Searching
            | CameraDiscoveryStatus::Failed(_) => HardwarePresence::Unknown,
        }
    }

    pub fn hardware_observation(&self) -> HardwareObservation {
        let derived_camera = self.hardware_presence();
        let mut observation = self.captured_observation;
        observation.camera = match derived_camera {
            HardwarePresence::Unknown => self.captured_observation.camera,
            other => other,
        };
        observation
    }

    pub fn set_observed_domain(
        &mut self,
        domain: HardwareDomain,
        presence: HardwarePresence,
    ) -> bool {
        let slot = match domain {
            HardwareDomain::Camera => &mut self.captured_observation.camera,
            HardwareDomain::Display => &mut self.captured_observation.display,
            HardwareDomain::WaveformGenerator => &mut self.captured_observation.waveform_generator,
            HardwareDomain::Oscilloscope => &mut self.captured_observation.oscilloscope,
            HardwareDomain::Piezo => &mut self.captured_observation.piezo,
        };
        if *slot == presence {
            return false;
        }
        *slot = presence;
        self.bump();
        true
    }

    pub fn set_observation(&mut self, observation: HardwareObservation) -> bool {
        if self.captured_observation == observation {
            return false;
        }
        self.captured_observation = observation;
        self.bump();
        true
    }

    pub fn begin_auto_connect_attempt(&mut self) -> u64 {
        self.snapshot.auto_connect_generation =
            self.snapshot.auto_connect_generation.wrapping_add(1).max(1);
        self.bump();
        self.snapshot.auto_connect_generation
    }

    pub fn reset_auto_connect(&mut self) -> bool {
        let changed = self.snapshot.failure_class.is_some()
            || self.snapshot.retry_deadline_clock.is_some()
            || self.snapshot.retry_attempt != 0;
        self.snapshot.auto_connect_generation =
            self.snapshot.auto_connect_generation.wrapping_add(1).max(1);
        self.snapshot.failure_class = None;
        self.snapshot.retry_deadline_clock = None;
        self.snapshot.retry_attempt = 0;
        if changed {
            self.bump();
        }
        changed
    }

    pub fn record_auto_connect_failure(
        &mut self,
        generation: u64,
        clock: f64,
        class: AutoConnectFailureClass,
    ) -> Option<f64> {
        if generation != self.snapshot.auto_connect_generation {
            return None;
        }
        self.snapshot.failure_class = Some(class);
        if !class.retryable() {
            self.snapshot.retry_deadline_clock = None;
            self.bump();
            return None;
        }
        self.snapshot.retry_attempt = self.snapshot.retry_attempt.saturating_add(1);
        let exponent = self.snapshot.retry_attempt.min(3);
        let delay = (AUTO_CONNECT_MIN_RETRY_SECONDS * f64::from(1_u32 << exponent))
            .min(AUTO_CONNECT_MAX_RETRY_SECONDS);
        let deadline = clock + delay;
        self.snapshot.retry_deadline_clock = Some(deadline);
        self.bump();
        Some(deadline)
    }

    pub fn take_due_auto_connect_retry(&mut self, clock: f64) -> Option<u64> {
        let deadline = self.snapshot.retry_deadline_clock?;
        if clock < deadline {
            return None;
        }
        self.snapshot.retry_deadline_clock = None;
        self.bump();
        Some(self.snapshot.auto_connect_generation)
    }
}

#[derive(Debug)]
pub enum CameraProbeError {
    Catalog {
        source: native_camera::CameraDiscoveryError,
    },
}

impl Display for CameraProbeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Catalog { source } => source.fmt(formatter),
        }
    }
}

impl std::error::Error for CameraProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Catalog { source } => Some(source),
        }
    }
}

#[derive(Debug)]
pub enum DiscoveryError {
    Closed,
    NotDetected,
    NotFound { selector: Option<CameraSelector> },
    Ambiguous { candidates: Vec<CameraCandidate> },
    StaleGeneration { current: u64, requested: u64 },
    Thread { source: std::io::Error },
}

impl Display for DiscoveryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("camera discovery is closed"),
            Self::NotDetected => formatter.write_str("no detected camera is available to connect"),
            Self::NotFound {
                selector: Some(selector),
            } => {
                write!(
                    formatter,
                    "detected camera {} was not found",
                    selector.label()
                )
            }
            Self::NotFound { selector: None } => {
                formatter.write_str("no supported camera was detected")
            }
            Self::Ambiguous { candidates } => {
                write!(
                    formatter,
                    "{} distinct cameras require explicit selection",
                    candidates.len()
                )
            }
            Self::StaleGeneration { current, requested } => {
                write!(
                    formatter,
                    "camera discovery generation {requested} is stale; current generation is {current}"
                )
            }
            Self::Thread { source } => {
                write!(formatter, "could not start discovery worker: {source}")
            }
        }
    }
}

impl std::error::Error for DiscoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread { source } => Some(source),
            Self::Closed
            | Self::NotDetected
            | Self::NotFound { .. }
            | Self::Ambiguous { .. }
            | Self::StaleGeneration { .. } => None,
        }
    }
}

fn probe_builtin() -> Result<Vec<CameraCandidate>, CameraProbeError> {
    let discovered = CameraCatalog::builtin()
        .discover()
        .map_err(|source| CameraProbeError::Catalog { source })?;
    Ok(discovered
        .into_iter()
        .map(|camera| {
            let supported = camera.is_supported();
            let display_name = camera.display_name;
            let serial = camera.serial.known().map(str::to_owned);
            let provider = camera.provider.as_str().to_owned();
            let model = camera.model.as_str().to_owned();
            CameraCandidate {
                display_name,
                serial,
                bus_number: camera.bus_number,
                address: camera.address,
                speed: match camera.speed {
                    native_camera::CameraUsbSpeed::Unknown => CameraUsbSpeed::Unknown,
                    native_camera::CameraUsbSpeed::Low => CameraUsbSpeed::Low,
                    native_camera::CameraUsbSpeed::Full => CameraUsbSpeed::Full,
                    native_camera::CameraUsbSpeed::High => CameraUsbSpeed::High,
                    native_camera::CameraUsbSpeed::Super => CameraUsbSpeed::Super,
                    native_camera::CameraUsbSpeed::SuperPlus => CameraUsbSpeed::SuperPlus,
                },
                supported,
                provider,
                model,
            }
        })
        .collect())
}

pub type CameraProbe = dyn Fn() -> Result<Vec<CameraCandidate>, CameraProbeError> + Send + Sync;

struct DiscoveryState {
    core: CameraDiscoveryCore,
    pending_generation: Option<u64>,
    closed: bool,
}

struct DiscoveryShared {
    state: Mutex<DiscoveryState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
    probe: Arc<CameraProbe>,
}

pub struct CameraDiscovery {
    shared: Arc<DiscoveryShared>,
    worker: Option<JoinHandle<()>>,
    wake: Arc<WakeNotify>,
    closed: AtomicBool,
}

impl CameraDiscovery {
    pub fn new(wake: Arc<WakeNotify>) -> Self {
        let probe: Arc<CameraProbe> = Arc::new(probe_builtin);
        Self::with_probe(wake, probe)
    }

    pub fn with_probe(wake: Arc<WakeNotify>, probe: Arc<CameraProbe>) -> Self {
        Self {
            shared: Arc::new(DiscoveryShared {
                state: Mutex::new(DiscoveryState {
                    core: CameraDiscoveryCore::new(),
                    pending_generation: None,
                    closed: false,
                }),
                condvar: Condvar::new(),
                wake: Arc::clone(&wake),
                probe,
            }),
            worker: None,
            wake,
            closed: AtomicBool::new(false),
        }
    }

    pub fn snapshot(&self) -> CameraDiscoverySnapshot {
        lock_unpoisoned(&self.shared.state).core.snapshot().clone()
    }

    pub fn revision(&self) -> u64 {
        lock_unpoisoned(&self.shared.state).core.revision()
    }

    pub fn hardware_observation(&self) -> HardwareObservation {
        lock_unpoisoned(&self.shared.state)
            .core
            .hardware_observation()
    }

    pub fn hardware_presence(&self) -> HardwarePresence {
        lock_unpoisoned(&self.shared.state).core.hardware_presence()
    }

    pub fn set_observed_domain(
        &mut self,
        domain: HardwareDomain,
        presence: HardwarePresence,
    ) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.set_observed_domain(domain, presence)
        };
        if changed {
            self.wake.wake();
        }
        changed
    }

    pub fn set_observation(&mut self, observation: HardwareObservation) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.set_observation(observation)
        };
        if changed {
            self.wake.wake();
        }
        changed
    }

    pub fn begin_search(&mut self) -> Result<u64, DiscoveryError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DiscoveryError::Closed);
        }
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.closed {
                return Err(DiscoveryError::Closed);
            }
            let generation = state.core.begin_search();
            state.pending_generation = Some(generation);
            generation
        };
        self.shared.condvar.notify_all();
        if self.worker.is_none() {
            let shared = Arc::clone(&self.shared);
            let handle = thread::Builder::new()
                .name("rune-camera-discovery".to_owned())
                .spawn(move || run_discovery_worker(shared))
                .map_err(|source| DiscoveryError::Thread { source })?;
            self.worker = Some(handle);
        }
        self.wake.wake();
        Ok(generation)
    }

    pub fn cancel_search(&mut self) -> bool {
        let changed = locus_cancel(&self.shared);
        if changed {
            self.wake.wake();
        }
        changed
    }

    pub fn request_manual_connect(
        &mut self,
        selector: Option<CameraSelector>,
    ) -> Result<CameraCandidate, DiscoveryError> {
        let result = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.request_manual_connect(selector)
        };
        self.wake.wake();
        result
    }

    pub fn resolve_ambiguity(
        &mut self,
        generation: u64,
        selector: CameraSelector,
    ) -> Result<CameraCandidate, DiscoveryError> {
        let result = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.resolve_ambiguity(generation, selector)
        };
        self.wake.wake();
        result
    }

    pub fn begin_auto_connect_attempt(&mut self) -> u64 {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.begin_auto_connect_attempt()
        };
        self.wake.wake();
        generation
    }

    pub fn reset_auto_connect(&mut self) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.reset_auto_connect()
        };
        if changed {
            self.wake.wake();
        }
        changed
    }

    pub fn record_auto_connect_failure(
        &mut self,
        generation: u64,
        clock: f64,
        class: AutoConnectFailureClass,
    ) -> Option<f64> {
        let deadline = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state
                .core
                .record_auto_connect_failure(generation, clock, class)
        };
        if deadline.is_some() {
            self.wake.wake();
        }
        deadline
    }

    pub fn take_due_auto_connect_retry(&mut self, clock: f64) -> Option<u64> {
        let mut state = lock_unpoisoned(&self.shared.state);
        state.core.take_due_auto_connect_retry(clock)
    }

    pub fn shutdown(&mut self) {
        self.closed.store(true, Ordering::Release);
        {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.closed = true;
            state.pending_generation = None;
            state.core.cancel_search();
        }
        self.shared.condvar.notify_all();
        self.wake.wake();
    }
}

impl Drop for CameraDiscovery {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        let mut state = lock_unpoisoned(&self.shared.state);
        state.closed = true;
        state.pending_generation = None;
        state.core.cancel_search();
        drop(state);
        self.shared.condvar.notify_all();
    }
}

fn locus_cancel(shared: &Arc<DiscoveryShared>) -> bool {
    let mut state = lock_unpoisoned(&shared.state);
    state.pending_generation = None;
    state.core.cancel_search()
}

fn run_discovery_worker(shared: Arc<DiscoveryShared>) {
    loop {
        let generation = {
            let mut state = lock_unpoisoned(&shared.state);
            loop {
                if state.closed {
                    return;
                }
                if let Some(generation) = state.pending_generation.take() {
                    break generation;
                }
                state = wait_unpoisoned(&shared.condvar, state);
            }
        };
        let result = (shared.probe.as_ref())();
        let changed = {
            let mut state = lock_unpoisoned(&shared.state);
            if state.closed {
                return;
            }
            match result {
                Ok(candidates) => state.core.accept_result(generation, Ok(candidates)),
                Err(error) => state.core.accept_result(generation, Err(error.to_string())),
            }
        };
        if changed {
            shared.wake.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AutoConnectFailureClass, CameraCandidate, CameraDiscoveryCore, CameraSelector,
        CameraUsbSpeed, DiscoveryError,
    };
    use app_service_core::{HardwareDomain, HardwarePresence};

    fn candidate(serial: &str, supported: bool) -> CameraCandidate {
        CameraCandidate {
            display_name: format!("EVK4 {serial}"),
            serial: Some(serial.to_owned()),
            bus_number: 1,
            address: 2,
            speed: CameraUsbSpeed::Super,
            supported,
            provider: "prophesee".to_owned(),
            model: "evk4".to_owned(),
        }
    }

    #[test]
    fn stale_probe_results_cannot_replace_newer_search_generation() {
        let mut core = CameraDiscoveryCore::new();
        let first = core.begin_search();
        let second = core.begin_search();
        assert!(first < second);
        assert!(core.accept_result(second, Ok(vec![candidate("A", true)])));
        assert!(!core.accept_result(first, Ok(vec![candidate("B", true)])));
        assert_eq!(core.snapshot().stale_results, 1);
        assert_eq!(core.snapshot().status.supported_count(), 1);
        assert_eq!(core.hardware_presence(), HardwarePresence::Available);
    }

    #[test]
    fn manual_connect_never_guesses_between_distinct_cameras() {
        let mut core = CameraDiscoveryCore::new();
        let generation = core.begin_search();
        assert!(core.accept_result(
            generation,
            Ok(vec![candidate("A", true), candidate("B", true)])
        ));
        let ambiguous = core.request_manual_connect(None);
        assert!(matches!(ambiguous, Err(DiscoveryError::Ambiguous { .. })));
        assert_eq!(core.hardware_presence(), HardwarePresence::Ambiguous);
        assert!(core.snapshot().ambiguity.is_some());
        let resolved = core
            .resolve_ambiguity(generation, CameraSelector::Serial("B".to_owned()))
            .expect("explicit serial resolves ambiguity");
        assert_eq!(resolved.serial.as_deref(), Some("B"));
        assert_eq!(
            core.snapshot().active_identity,
            Some(CameraSelector::Serial("B".to_owned()))
        );
        assert_eq!(core.hardware_presence(), HardwarePresence::Available);
        assert!(matches!(
            core.resolve_ambiguity(generation + 1, CameraSelector::Serial("A".to_owned())),
            Err(DiscoveryError::StaleGeneration { .. })
        ));
    }

    #[test]
    fn not_found_and_failed_results_keep_unknown_or_absent_distinct() {
        let mut core = CameraDiscoveryCore::new();
        let generation = core.begin_search();
        assert_eq!(core.hardware_presence(), HardwarePresence::Unknown);
        assert!(core.accept_result(generation, Ok(Vec::new())));
        assert_eq!(core.snapshot().status.name(), "not_found");
        assert_eq!(core.hardware_presence(), HardwarePresence::Absent);
        let next = core.begin_search();
        assert!(core.accept_result(next, Err("usb permission denied".to_owned())));
        assert_eq!(core.snapshot().status.name(), "failed");
        assert_eq!(core.hardware_presence(), HardwarePresence::Unknown);
        assert!(matches!(
            core.request_manual_connect(None),
            Err(DiscoveryError::NotDetected)
        ));
    }

    #[test]
    fn auto_connect_retry_backoff_is_generation_fenced_and_optional_domains_are_status() {
        let mut core = CameraDiscoveryCore::new();
        let generation = core.begin_auto_connect_attempt();
        assert_eq!(
            core.record_auto_connect_failure(generation, 10.0, AutoConnectFailureClass::Transient),
            Some(12.0)
        );
        assert_eq!(
            core.record_auto_connect_failure(
                generation.wrapping_add(1),
                10.0,
                AutoConnectFailureClass::Transient
            ),
            None
        );
        assert_eq!(core.take_due_auto_connect_retry(11.9), None);
        assert_eq!(core.take_due_auto_connect_retry(12.0), Some(generation));
        let permanent = core.begin_auto_connect_attempt();
        assert_eq!(
            core.record_auto_connect_failure(permanent, 20.0, AutoConnectFailureClass::Unsupported),
            None
        );
        assert!(core.snapshot().retry_deadline_clock.is_none());
        assert!(core.set_observed_domain(HardwareDomain::Piezo, HardwarePresence::Absent));
        assert_eq!(core.hardware_observation().piezo, HardwarePresence::Absent);
        assert_eq!(core.hardware_presence(), HardwarePresence::Unknown);
    }
}
