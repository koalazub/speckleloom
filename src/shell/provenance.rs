use crate::*;
use gpui::{Task, WindowHandle};

#[derive(Default)]
pub(crate) enum ProvenanceWindowPhase {
    #[default]
    Closed,
    Inspecting {
        handle: Option<WindowHandle<recording_context_ui::RecordingContextWindow>>,
        task: Task<()>,
        cancellation: recording_provenance::InspectionCancellation,
    },
    Open {
        handle: WindowHandle<recording_context_ui::RecordingContextWindow>,
    },
}

#[derive(Default)]
pub(crate) struct ProvenanceWindowState {
    pub(crate) generation: u64,
    pub(crate) phase: ProvenanceWindowPhase,
}

impl ProvenanceWindowState {
    pub(crate) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                handle: Some(handle),
                ..
            }
            | ProvenanceWindowPhase::Open { handle } => ProvenanceWindowPhase::Open { handle },
            ProvenanceWindowPhase::Inspecting { handle: None, .. }
            | ProvenanceWindowPhase::Closed => ProvenanceWindowPhase::Closed,
        };
    }

    pub(crate) fn begin_inspection(
        &mut self,
        task: Task<()>,
        cancellation: recording_provenance::InspectionCancellation,
    ) {
        let handle = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting { handle, .. } => handle,
            ProvenanceWindowPhase::Open { handle } => Some(handle),
            ProvenanceWindowPhase::Closed => None,
        };
        self.phase = ProvenanceWindowPhase::Inspecting {
            handle,
            task,
            cancellation,
        };
    }

    pub(crate) fn finish_inspection(&mut self) {
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                handle: Some(handle),
                ..
            }
            | ProvenanceWindowPhase::Open { handle } => ProvenanceWindowPhase::Open { handle },
            ProvenanceWindowPhase::Inspecting { handle: None, .. }
            | ProvenanceWindowPhase::Closed => ProvenanceWindowPhase::Closed,
        };
    }

    pub(crate) fn open(
        &mut self,
        handle: WindowHandle<recording_context_ui::RecordingContextWindow>,
    ) -> Option<WindowHandle<recording_context_ui::RecordingContextWindow>> {
        let previous = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting { handle, .. } => handle,
            ProvenanceWindowPhase::Open { handle } => Some(handle),
            ProvenanceWindowPhase::Closed => None,
        };
        self.phase = ProvenanceWindowPhase::Open { handle };
        previous
    }

    pub(crate) fn is_inspecting(&self) -> bool {
        matches!(self.phase, ProvenanceWindowPhase::Inspecting { .. })
    }

    pub(crate) fn active_handle(
        &self,
    ) -> Option<WindowHandle<recording_context_ui::RecordingContextWindow>> {
        match &self.phase {
            ProvenanceWindowPhase::Inspecting { handle, .. } => *handle,
            ProvenanceWindowPhase::Open { handle } => Some(*handle),
            ProvenanceWindowPhase::Closed => None,
        }
    }

    pub(crate) fn clear_handle(&mut self) {
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                task, cancellation, ..
            } => ProvenanceWindowPhase::Inspecting {
                handle: None,
                task,
                cancellation,
            },
            ProvenanceWindowPhase::Open { .. } | ProvenanceWindowPhase::Closed => {
                ProvenanceWindowPhase::Closed
            }
        };
    }
}
