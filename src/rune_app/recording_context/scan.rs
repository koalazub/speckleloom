use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::evidence::RecordingProvenance;
use super::provenance::{InspectionCancellation, RecordingProvenanceError, load_provenance};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProvenanceLoadState {
    #[default]
    Idle,
    Loading {
        path: PathBuf,
        generation: u64,
    },
    Loaded {
        path: PathBuf,
        generation: u64,
    },
    Failed {
        path: PathBuf,
        generation: u64,
    },
    Cancelled {
        path: PathBuf,
        generation: u64,
    },
}

impl ProvenanceLoadState {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Idle => None,
            Self::Loading { path, .. }
            | Self::Loaded { path, .. }
            | Self::Failed { path, .. }
            | Self::Cancelled { path, .. } => Some(path),
        }
    }

    pub fn generation(&self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Loading { generation, .. }
            | Self::Loaded { generation, .. }
            | Self::Failed { generation, .. }
            | Self::Cancelled { generation, .. } => Some(*generation),
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProvenanceScanOutcome {
    Applied,
    StaleGeneration,
    Cancelled,
    NotLoading,
}

#[derive(Clone, Debug)]
pub struct ProvenanceScanTicket {
    generation: u64,
    path: PathBuf,
    token: Arc<AtomicBool>,
}

impl ProvenanceScanTicket {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.token)
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.load(Ordering::Acquire)
    }

    pub fn run(&self) -> ProvenanceScanResult {
        ProvenanceScanResult {
            generation: self.generation,
            result: load_provenance(&self.path, self.token.as_ref()),
        }
    }
}

#[derive(Debug)]
pub struct ProvenanceScanResult {
    pub generation: u64,
    pub result: Result<RecordingProvenance, RecordingProvenanceError>,
}

struct ActiveScan {
    generation: u64,
    path: PathBuf,
    cancellation: InspectionCancellation,
}

pub struct ProvenanceScanState {
    generation: u64,
    active: Option<ActiveScan>,
    load: ProvenanceLoadState,
    provenance: Option<RecordingProvenance>,
    error: Option<RecordingProvenanceError>,
}

impl Default for ProvenanceScanState {
    fn default() -> Self {
        Self {
            generation: 0,
            active: None,
            load: ProvenanceLoadState::Idle,
            provenance: None,
            error: None,
        }
    }
}

impl ProvenanceScanState {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn load_state(&self) -> &ProvenanceLoadState {
        &self.load
    }

    pub fn provenance(&self) -> Option<&RecordingProvenance> {
        self.provenance.as_ref()
    }

    pub fn error(&self) -> Option<&RecordingProvenanceError> {
        self.error.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.active.is_some()
    }

    pub fn install_loaded(&mut self, provenance: RecordingProvenance) {
        self.cancel_active();
        self.generation = self.generation.saturating_add(1);
        let path = provenance.path.clone();
        self.provenance = Some(provenance);
        self.error = None;
        self.load = ProvenanceLoadState::Loaded {
            path,
            generation: self.generation,
        };
    }

    pub fn reset(&mut self) {
        self.cancel_active();
        self.generation = self.generation.saturating_add(1);
        self.load = ProvenanceLoadState::Idle;
        self.provenance = None;
        self.error = None;
    }

    pub fn begin(&mut self, path: PathBuf) -> ProvenanceScanTicket {
        self.cancel_active();
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let cancellation = InspectionCancellation::default();
        let token = cancellation.token();
        self.active = Some(ActiveScan {
            generation,
            path: path.clone(),
            cancellation,
        });
        self.provenance = None;
        self.error = None;
        self.load = ProvenanceLoadState::Loading {
            path: path.clone(),
            generation,
        };
        ProvenanceScanTicket {
            generation,
            path,
            token,
        }
    }

    pub fn cancel(&mut self) -> Option<u64> {
        let active_scan = self.active.take()?;
        let active_generation = active_scan.generation;
        let active_path = active_scan.path.clone();
        active_scan.cancellation.cancel();
        self.generation = self.generation.saturating_add(1);
        self.provenance = None;
        self.error = None;
        self.load = ProvenanceLoadState::Cancelled {
            path: active_path,
            generation: active_generation,
        };
        Some(active_generation)
    }

    pub fn finish(
        &mut self,
        generation: u64,
        result: Result<RecordingProvenance, RecordingProvenanceError>,
    ) -> ProvenanceScanOutcome {
        let active_generation = match self.active.as_ref() {
            Some(active) if active.generation == generation => active.generation,
            Some(_) => return ProvenanceScanOutcome::StaleGeneration,
            None => {
                return match &self.load {
                    ProvenanceLoadState::Cancelled {
                        generation: cancelled_generation,
                        ..
                    } if *cancelled_generation == generation => ProvenanceScanOutcome::Cancelled,
                    _ => ProvenanceScanOutcome::StaleGeneration,
                };
            }
        };
        let active_cancelled = match self.active.as_ref() {
            Some(active) => active.cancellation.is_cancelled(),
            None => true,
        };
        let active_path = match self.active.take() {
            Some(active) => active.path,
            None => return ProvenanceScanOutcome::NotLoading,
        };
        if active_cancelled {
            self.provenance = None;
            self.error = None;
            self.load = ProvenanceLoadState::Cancelled {
                path: active_path,
                generation: active_generation,
            };
            return ProvenanceScanOutcome::Cancelled;
        }
        match result {
            Ok(provenance) => {
                self.provenance = Some(provenance);
                self.error = None;
                self.load = ProvenanceLoadState::Loaded {
                    path: active_path,
                    generation: active_generation,
                };
                ProvenanceScanOutcome::Applied
            }
            Err(error) if error.is_cancelled() => {
                self.provenance = None;
                self.error = Some(error);
                self.load = ProvenanceLoadState::Cancelled {
                    path: active_path,
                    generation: active_generation,
                };
                ProvenanceScanOutcome::Cancelled
            }
            Err(error) => {
                self.provenance = None;
                self.error = Some(error);
                self.load = ProvenanceLoadState::Failed {
                    path: active_path,
                    generation: active_generation,
                };
                ProvenanceScanOutcome::Applied
            }
        }
    }

    fn cancel_active(&mut self) {
        if let Some(active_scan) = self.active.take() {
            active_scan.cancellation.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &str) -> RecordingProvenance {
        RecordingProvenance {
            path: PathBuf::from(path),
            ..Default::default()
        }
    }

    #[test]
    fn stale_scan_results_are_rejected_by_generation_fencing()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ProvenanceScanState::default();
        let first = state.begin(PathBuf::from("first.mcap"));
        assert_eq!(first.generation(), 1);
        assert!(matches!(
            state.load_state(),
            ProvenanceLoadState::Loading { .. }
        ));
        assert!(!first.is_cancelled());
        let second = state.begin(PathBuf::from("second.mcap"));
        assert_eq!(second.generation(), 2);
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
        let stale_outcome = state.finish(first.generation(), Ok(fixture("first.mcap")));
        assert_eq!(stale_outcome, ProvenanceScanOutcome::StaleGeneration);
        assert!(state.provenance().is_none());
        assert!(matches!(
            state.load_state(),
            ProvenanceLoadState::Loading { .. }
        ));
        let applied = state.finish(second.generation(), Ok(fixture("second.mcap")));
        assert_eq!(applied, ProvenanceScanOutcome::Applied);
        let loaded = state.provenance().ok_or("loaded provenance")?;
        assert_eq!(loaded.path, PathBuf::from("second.mcap"));
        assert!(matches!(
            state.load_state(),
            ProvenanceLoadState::Loaded { generation: 2, .. }
        ));
        Ok(())
    }

    #[test]
    fn cancel_marks_token_and_rejects_late_completion() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ProvenanceScanState::default();
        let ticket = state.begin(PathBuf::from("scan.mcap"));
        let token = ticket.token();
        assert!(!token.load(Ordering::Acquire));
        let cancelled_generation = state.cancel().ok_or("active scan generation")?;
        assert_eq!(cancelled_generation, ticket.generation());
        assert!(token.load(Ordering::Acquire));
        assert!(ticket.is_cancelled());
        assert!(matches!(
            state.load_state(),
            ProvenanceLoadState::Cancelled { generation, .. } if *generation == ticket.generation()
        ));
        let late = state.finish(ticket.generation(), Ok(fixture("scan.mcap")));
        assert_eq!(late, ProvenanceScanOutcome::Cancelled);
        assert!(state.provenance().is_none());
        assert!(state.error().is_none());
        let stale = state.finish(
            ticket.generation().saturating_add(99),
            Ok(fixture("other.mcap")),
        );
        assert_eq!(stale, ProvenanceScanOutcome::StaleGeneration);
        Ok(())
    }

    #[test]
    fn failed_scan_stores_typed_error_and_load_state() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ProvenanceScanState::default();
        let ticket = state.begin(PathBuf::from("broken.mcap"));
        let applied = state.finish(ticket.generation(), Err(RecordingProvenanceError::NotMcap));
        assert_eq!(applied, ProvenanceScanOutcome::Applied);
        assert!(matches!(
            state.load_state(),
            ProvenanceLoadState::Failed { generation, .. } if *generation == ticket.generation()
        ));
        assert!(matches!(
            state.error(),
            Some(RecordingProvenanceError::NotMcap)
        ));
        assert!(state.provenance().is_none());
        Ok(())
    }

    #[test]
    fn cancelled_ticket_run_returns_typed_cancelled_error() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut state = ProvenanceScanState::default();
        let ticket = state.begin(PathBuf::from("cancelled.mcap"));
        ticket.token().store(true, Ordering::Release);
        let scan_result = ticket.run();
        assert_eq!(scan_result.generation, ticket.generation());
        let scan_error = scan_result
            .result
            .err()
            .ok_or("cancelled ticket must fail")?;
        assert!(matches!(
            scan_error,
            RecordingProvenanceError::Cancelled { .. }
        ));
        assert!(scan_error.is_cancelled());
        assert!(std::error::Error::source(&scan_error).is_some());
        Ok(())
    }

    #[test]
    fn install_loaded_advances_generation_and_cancels_active_scan()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ProvenanceScanState::default();
        let ticket = state.begin(PathBuf::from("pending.mcap"));
        state.install_loaded(fixture("loaded.mcap"));
        assert!(ticket.is_cancelled());
        let loaded = state.provenance().ok_or("loaded provenance")?;
        assert_eq!(loaded.path, PathBuf::from("loaded.mcap"));
        assert!(state.generation() > ticket.generation());
        let late = state.finish(ticket.generation(), Ok(fixture("pending.mcap")));
        assert_eq!(late, ProvenanceScanOutcome::StaleGeneration);
        Ok(())
    }
}
