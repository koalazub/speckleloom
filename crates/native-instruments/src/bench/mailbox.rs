use std::sync::{Arc, Condvar, Mutex};

use crate::bench::status::{BenchInstrumentCommand, BenchInstrumentTargets};
use crate::instrument::CapturedDisplaySettings;
use crate::preset::BenchPreset;
use crate::scope::ScopeChannel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayCommandKind {
    Off,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum MailboxLifecycle {
    #[default]
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingDisplayCommand {
    sequence: u64,
    kind: DisplayCommandKind,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingSeedCaptures {
    sequence: u64,
    captured: CapturedDisplaySettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingLvdtCommand {
    sequence: u64,
    channel: ScopeChannel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingSetupCommand {
    sequence: u64,
    command: BenchInstrumentCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MailboxSlot {
    Display,
    Query,
    Lvdt,
    Seed,
    Setup,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SetupRequest {
    Stage {
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
    ArmForRecording {
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
}

struct MailboxState {
    lifecycle: MailboxLifecycle,
    next_sequence: u64,
    next_display_generation: u64,
    completed_display_generation: u64,
    next_setup_generation: u64,
    active: Option<BenchInstrumentCommand>,
    pending_display: Option<PendingDisplayCommand>,
    pending_query: Option<u64>,
    pending_lvdt: Option<PendingLvdtCommand>,
    pending_seed: Option<PendingSeedCaptures>,
    pending_setup: Option<PendingSetupCommand>,
}

impl Default for MailboxState {
    fn default() -> Self {
        Self {
            lifecycle: MailboxLifecycle::Open,
            next_sequence: 0,
            next_display_generation: 0,
            completed_display_generation: 0,
            next_setup_generation: 1,
            active: None,
            pending_display: None,
            pending_query: None,
            pending_lvdt: None,
            pending_seed: None,
            pending_setup: None,
        }
    }
}

impl MailboxState {
    fn allocate_sequence(&mut self) -> u64 {
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.next_sequence
    }

    fn allocate_display_generation(&mut self) -> u64 {
        self.next_display_generation = self.next_display_generation.saturating_add(1);
        self.next_display_generation
    }

    fn allocate_setup_generation(&mut self) -> u64 {
        let generation = self.next_setup_generation;
        self.next_setup_generation = self.next_setup_generation.saturating_add(1);
        generation
    }

    fn active_display(&self) -> Option<(DisplayCommandKind, u64)> {
        match self.active {
            Some(BenchInstrumentCommand::SetDisplaysOff { generation }) => {
                Some((DisplayCommandKind::Off, generation))
            }
            Some(BenchInstrumentCommand::SetDisplaysOn { generation }) => {
                Some((DisplayCommandKind::On, generation))
            }
            _ => None,
        }
    }

    fn enqueue_display(&mut self, kind: DisplayCommandKind) -> u64 {
        let active = self.active_display();
        if let Some((active_kind, active_generation)) = active {
            if let Some(pending) = self.pending_display {
                if pending.kind == kind && self.completed_display_generation < pending.generation {
                    return pending.generation;
                }
                if active_kind == kind && self.completed_display_generation < active_generation {
                    self.pending_display = None;
                    return active_generation;
                }
                let generation = self.allocate_display_generation();
                let sequence = self.allocate_sequence();
                self.pending_display = Some(PendingDisplayCommand {
                    sequence,
                    kind,
                    generation,
                });
                return generation;
            }
            if active_kind == kind && self.completed_display_generation < active_generation {
                return active_generation;
            }
            let generation = self.allocate_display_generation();
            let sequence = self.allocate_sequence();
            self.pending_display = Some(PendingDisplayCommand {
                sequence,
                kind,
                generation,
            });
            return generation;
        }
        if let Some(pending) = self.pending_display {
            if pending.kind == kind && self.completed_display_generation < pending.generation {
                return pending.generation;
            }
            let generation = self.allocate_display_generation();
            let sequence = self.allocate_sequence();
            self.pending_display = Some(PendingDisplayCommand {
                sequence,
                kind,
                generation,
            });
            return generation;
        }
        let generation = self.allocate_display_generation();
        let sequence = self.allocate_sequence();
        self.pending_display = Some(PendingDisplayCommand {
            sequence,
            kind,
            generation,
        });
        generation
    }

    fn enqueue_query(&mut self) {
        if matches!(self.active, Some(BenchInstrumentCommand::QueryState))
            || self.pending_query.is_some()
        {
            return;
        }
        self.pending_query = Some(self.allocate_sequence());
    }

    fn enqueue_lvdt(&mut self, channel: ScopeChannel) {
        if let Some(pending) = self.pending_lvdt.as_mut() {
            pending.channel = channel;
            return;
        }
        if matches!(
            self.active,
            Some(BenchInstrumentCommand::MeasureLvdt { channel: active })
                if active == channel
        ) {
            return;
        }
        let sequence = self.allocate_sequence();
        self.pending_lvdt = Some(PendingLvdtCommand { sequence, channel });
    }

    fn enqueue_seed(&mut self, captured: CapturedDisplaySettings) {
        if let Some(pending) = self.pending_seed.as_mut() {
            pending.captured = merge_captured_display_settings(pending.captured, captured);
            return;
        }
        let sequence = self.allocate_sequence();
        self.pending_seed = Some(PendingSeedCaptures { sequence, captured });
    }

    fn enqueue_setup(&mut self, request: SetupRequest) -> u64 {
        let generation = self.allocate_setup_generation();
        let sequence = self.allocate_sequence();
        let command = match request {
            SetupRequest::Stage { targets, preset } => BenchInstrumentCommand::StageSetup {
                generation,
                targets,
                preset,
            },
            SetupRequest::ArmForRecording { targets, preset } => {
                BenchInstrumentCommand::ArmForRecording {
                    generation,
                    targets,
                    preset,
                }
            }
        };
        self.pending_setup = Some(PendingSetupCommand { sequence, command });
        generation
    }

    fn select_slot(chosen: &mut Option<(u64, MailboxSlot)>, sequence: u64, slot: MailboxSlot) {
        match chosen {
            Some((current, _)) if *current <= sequence => {}
            _ => *chosen = Some((sequence, slot)),
        }
    }

    fn pop_next(&mut self) -> Option<BenchInstrumentCommand> {
        let mut chosen: Option<(u64, MailboxSlot)> = None;
        if let Some(pending) = self.pending_display {
            Self::select_slot(&mut chosen, pending.sequence, MailboxSlot::Display);
        }
        if let Some(sequence) = self.pending_query {
            Self::select_slot(&mut chosen, sequence, MailboxSlot::Query);
        }
        if let Some(pending) = self.pending_lvdt {
            Self::select_slot(&mut chosen, pending.sequence, MailboxSlot::Lvdt);
        }
        if let Some(pending) = self.pending_seed {
            Self::select_slot(&mut chosen, pending.sequence, MailboxSlot::Seed);
        }
        if let Some(pending) = self.pending_setup {
            Self::select_slot(&mut chosen, pending.sequence, MailboxSlot::Setup);
        }
        let (_, slot) = chosen?;
        let command = match slot {
            MailboxSlot::Display => {
                let pending = self.pending_display.take()?;
                match pending.kind {
                    DisplayCommandKind::Off => BenchInstrumentCommand::SetDisplaysOff {
                        generation: pending.generation,
                    },
                    DisplayCommandKind::On => BenchInstrumentCommand::SetDisplaysOn {
                        generation: pending.generation,
                    },
                }
            }
            MailboxSlot::Query => {
                self.pending_query = None;
                BenchInstrumentCommand::QueryState
            }
            MailboxSlot::Lvdt => {
                let pending = self.pending_lvdt.take()?;
                BenchInstrumentCommand::MeasureLvdt {
                    channel: pending.channel,
                }
            }
            MailboxSlot::Seed => {
                let pending = self.pending_seed.take()?;
                BenchInstrumentCommand::SeedCaptures(pending.captured)
            }
            MailboxSlot::Setup => self.pending_setup.take()?.command,
        };
        self.active = Some(command);
        Some(command)
    }
}

pub(crate) fn merge_captured_display_settings(
    earlier: CapturedDisplaySettings,
    later: CapturedDisplaySettings,
) -> CapturedDisplaySettings {
    CapturedDisplaySettings {
        wavegen_display_on: earlier.wavegen_display_on.or(later.wavegen_display_on),
        scope_waveform_intensity: earlier
            .scope_waveform_intensity
            .or(later.scope_waveform_intensity),
        scope_labels_on: earlier.scope_labels_on.or(later.scope_labels_on),
        scope_ch4_display_on: earlier.scope_ch4_display_on.or(later.scope_ch4_display_on),
    }
}

pub(crate) struct BenchCommandMailbox {
    state: Mutex<MailboxState>,
    ready: Condvar,
}

impl BenchCommandMailbox {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState::default()),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MailboxState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn enqueue_display(&self, kind: DisplayCommandKind) -> Result<u64, MailboxClosed> {
        let result = {
            let mut state = self.lock();
            if state.lifecycle == MailboxLifecycle::Closed {
                Err(MailboxClosed)
            } else {
                Ok(state.enqueue_display(kind))
            }
        };
        if result.is_ok() {
            self.ready.notify_all();
        }
        result
    }

    pub(crate) fn enqueue_query(&self) -> Result<(), MailboxClosed> {
        {
            let mut state = self.lock();
            if state.lifecycle == MailboxLifecycle::Closed {
                return Err(MailboxClosed);
            }
            state.enqueue_query();
        }
        self.ready.notify_all();
        Ok(())
    }

    pub(crate) fn enqueue_lvdt(&self, channel: ScopeChannel) -> Result<(), MailboxClosed> {
        {
            let mut state = self.lock();
            if state.lifecycle == MailboxLifecycle::Closed {
                return Err(MailboxClosed);
            }
            state.enqueue_lvdt(channel);
        }
        self.ready.notify_all();
        Ok(())
    }

    pub(crate) fn enqueue_seed(
        &self,
        captured: CapturedDisplaySettings,
    ) -> Result<(), MailboxClosed> {
        {
            let mut state = self.lock();
            if state.lifecycle == MailboxLifecycle::Closed {
                return Err(MailboxClosed);
            }
            state.enqueue_seed(captured);
        }
        self.ready.notify_all();
        Ok(())
    }

    pub(crate) fn enqueue_setup(&self, request: SetupRequest) -> Result<u64, MailboxClosed> {
        let result = {
            let mut state = self.lock();
            if state.lifecycle == MailboxLifecycle::Closed {
                Err(MailboxClosed)
            } else {
                Ok(state.enqueue_setup(request))
            }
        };
        if result.is_ok() {
            self.ready.notify_all();
        }
        result
    }

    pub(crate) fn latest_setup_generation(&self) -> u64 {
        self.lock().next_setup_generation.saturating_sub(1)
    }

    pub(crate) fn next_command(&self) -> Option<BenchInstrumentCommand> {
        let mut state = self.lock();
        loop {
            if state.lifecycle == MailboxLifecycle::Closed {
                return None;
            }
            if let Some(command) = state.pop_next() {
                return Some(command);
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(crate) fn complete(&self, command: BenchInstrumentCommand) {
        let mut state = self.lock();
        if state.active == Some(command) {
            state.active = None;
        }
        if let BenchInstrumentCommand::SetDisplaysOff { generation }
        | BenchInstrumentCommand::SetDisplaysOn { generation } = command
        {
            state.completed_display_generation = state.completed_display_generation.max(generation);
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.lifecycle = MailboxLifecycle::Closed;
        state.pending_display = None;
        state.pending_query = None;
        state.pending_lvdt = None;
        state.pending_seed = None;
        state.pending_setup = None;
        drop(state);
        self.ready.notify_all();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MailboxClosed;

pub(crate) struct MailboxCloseGuard {
    pub(crate) mailbox: Arc<BenchCommandMailbox>,
}

impl Drop for MailboxCloseGuard {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}
