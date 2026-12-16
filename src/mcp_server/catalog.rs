use crate::agent_bridge::{BridgeCommand, BridgeTool};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::Value;
use std::sync::Arc;

pub(super) const SERVER_INSTRUCTIONS: &str = "Prophesee Capture MCP server backed by the running app supervisor state. Always check the stale flag and generation timestamps first and treat stale values as last-known. Piezo values are uncalibrated pin millivolts on the piezo device clock, not sensor aligned, and never calibrated force or contact timing. Configuration may be shadow state, which is not hardware readback. A recording stop is finalized only after flush, MCAP finalization, sync and close complete. Hardware-affecting operations go through supervisor gates in the app; this server never opens hardware and never writes files. Null means unknown and is never a fabricated zero.";
const WRITE_TOOL_SUFFIX: &str = " Routes through the in-app supervisor gates; this server never opens hardware, writes files, or bypasses interlocks, and returns the supervisor outcome verbatim.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpToolKind {
    Read(BridgeTool),
    Write(BridgeCommand),
}

impl McpToolKind {
    pub(super) const ALL: [Self; 16] = [
        Self::Read(BridgeTool::Snapshot),
        Self::Read(BridgeTool::Acquisition),
        Self::Read(BridgeTool::Recording),
        Self::Read(BridgeTool::Preview),
        Self::Read(BridgeTool::Piezo),
        Self::Read(BridgeTool::Discovery),
        Self::Read(BridgeTool::Configuration),
        Self::Read(BridgeTool::RecentDiagnostics),
        Self::Read(BridgeTool::Replay),
        Self::Read(BridgeTool::HotPixel),
        Self::Write(BridgeCommand::PausePreview),
        Self::Write(BridgeCommand::ResumePreview),
        Self::Write(BridgeCommand::StartRerunStream),
        Self::Write(BridgeCommand::StopRerunStream),
        Self::Write(BridgeCommand::StartRecording),
        Self::Write(BridgeCommand::StopRecording),
    ];

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Read(BridgeTool::Snapshot) => "get_app_snapshot",
            Self::Read(BridgeTool::Acquisition) => "get_acquisition_diagnostics",
            Self::Read(BridgeTool::Recording) => "get_recording_status",
            Self::Read(BridgeTool::Preview) => "get_preview_status",
            Self::Read(BridgeTool::Piezo) => "get_piezo_latest",
            Self::Read(BridgeTool::Discovery) => "get_camera_discovery",
            Self::Read(BridgeTool::Configuration) => "get_device_configuration",
            Self::Read(BridgeTool::RecentDiagnostics) => "get_recent_diagnostics",
            Self::Read(BridgeTool::Replay) => "get_replay_status",
            Self::Read(BridgeTool::HotPixel) => "get_hot_pixel_status",
            Self::Write(BridgeCommand::PausePreview) => "pause_preview",
            Self::Write(BridgeCommand::ResumePreview) => "resume_preview",
            Self::Write(BridgeCommand::StartRerunStream) => "start_rerun_stream",
            Self::Write(BridgeCommand::StopRerunStream) => "stop_rerun_stream",
            Self::Write(BridgeCommand::StartRecording) => "start_recording",
            Self::Write(BridgeCommand::StopRecording) => "stop_recording",
        }
    }

    pub(super) fn read_only(self) -> bool {
        matches!(self, Self::Read(_))
    }

    pub(super) fn description(self) -> String {
        let base = match self {
            Self::Read(BridgeTool::Snapshot) => {
                "Full application snapshot envelope including generation and staleness metadata and every section; nulls are preserved and unknown values are never fabricated as zero."
            }
            Self::Read(BridgeTool::Acquisition) => {
                "Acquisition diagnostics grouped by device identity and health, with units in field names; null means unknown."
            }
            Self::Read(BridgeTool::Recording) => {
                "Recording state and health. A recording is finalized only after flush, MCAP finalization, sync and close complete; an accepted stop request is not yet finalized."
            }
            Self::Read(BridgeTool::Preview) => {
                "Preview state including pause state and latest frame sequence."
            }
            Self::Read(BridgeTool::Piezo) => {
                "Latest piezo/contact sample as uncalibrated pin millivolts on the piezo device clock, not sensor aligned and not calibrated force or contact timing; null when no sample is available."
            }
            Self::Read(BridgeTool::Discovery) => {
                "Cached camera discovery results only; this tool never opens hardware to search for cameras."
            }
            Self::Read(BridgeTool::Configuration) => {
                "Device configuration with its origin; shadow values are locally retained state and are not hardware readback, and nulls mean unknown."
            }
            Self::Read(BridgeTool::RecentDiagnostics) => {
                "Most recent typed diagnostics grouped by device, acquisition health, recording, preview and visualization."
            }
            Self::Read(BridgeTool::Replay) => {
                "Replay and Rerun stream state for derived views; the MCAP event record remains authoritative."
            }
            Self::Read(BridgeTool::HotPixel) => "Hot-pixel detection and mask status.",
            Self::Write(BridgeCommand::PausePreview) => {
                "Pause live preview rendering without stopping acquisition or recording."
            }
            Self::Write(BridgeCommand::ResumePreview) => {
                "Resume live preview rendering after pause_preview."
            }
            Self::Write(BridgeCommand::StartRerunStream) => "Start the derived Rerun stream view.",
            Self::Write(BridgeCommand::StopRerunStream) => "Stop the derived Rerun stream view.",
            Self::Write(BridgeCommand::StartRecording) => {
                "Start recording through the supervisor recording gate."
            }
            Self::Write(BridgeCommand::StopRecording) => {
                "Request recording stop; the recording is finalized only after flush, MCAP finalization, sync and close complete, as reported by get_recording_status."
            }
        };
        if self.read_only() {
            base.to_string()
        } else {
            format!("{base}{WRITE_TOOL_SUFFIX}")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpResourceKind {
    Snapshot,
    AcquisitionDiagnostics,
    RecordingDiagnostics,
    PiezoLatest,
    Preview,
}

impl McpResourceKind {
    pub(super) const ALL: [Self; 5] = [
        Self::Snapshot,
        Self::AcquisitionDiagnostics,
        Self::RecordingDiagnostics,
        Self::PiezoLatest,
        Self::Preview,
    ];

    pub(super) fn from_uri(uri: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.uri() == uri)
    }

    pub(super) fn uri(self) -> &'static str {
        match self {
            Self::Snapshot => "prophesee://snapshot",
            Self::AcquisitionDiagnostics => "prophesee://diagnostics/acquisition",
            Self::RecordingDiagnostics => "prophesee://diagnostics/recording",
            Self::PiezoLatest => "prophesee://piezo/latest",
            Self::Preview => "prophesee://preview",
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::AcquisitionDiagnostics => "acquisition_diagnostics",
            Self::RecordingDiagnostics => "recording_diagnostics",
            Self::PiezoLatest => "piezo_latest",
            Self::Preview => "preview",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Snapshot => {
                "Full snapshot envelope with staleness metadata; check the stale flag before trusting any value."
            }
            Self::AcquisitionDiagnostics => "Acquisition diagnostics by device and health.",
            Self::RecordingDiagnostics => {
                "Recording diagnostics; finalized only after flush, MCAP finalization, sync and close complete."
            }
            Self::PiezoLatest => {
                "Latest piezo sample: uncalibrated pin millivolts on the piezo device clock, not sensor aligned, not calibrated force or contact timing; null when absent."
            }
            Self::Preview => "Preview status including pause state and frame sequence.",
        }
    }

    pub(super) fn bridge_tool(self) -> BridgeTool {
        match self {
            Self::Snapshot => BridgeTool::Snapshot,
            Self::AcquisitionDiagnostics => BridgeTool::Acquisition,
            Self::RecordingDiagnostics => BridgeTool::Recording,
            Self::PiezoLatest => BridgeTool::Piezo,
            Self::Preview => BridgeTool::Preview,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpPromptKind {
    TroubleshootNoEvents,
    VerifyRecordingFinalized,
    CheckPiezoStreaming,
}

impl McpPromptKind {
    pub(super) const ALL: [Self; 3] = [
        Self::TroubleshootNoEvents,
        Self::VerifyRecordingFinalized,
        Self::CheckPiezoStreaming,
    ];

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::TroubleshootNoEvents => "troubleshoot_no_events",
            Self::VerifyRecordingFinalized => "verify_recording_finalized",
            Self::CheckPiezoStreaming => "check_piezo_streaming",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::TroubleshootNoEvents => {
                "Diagnose why no camera events are arriving, starting with a staleness check."
            }
            Self::VerifyRecordingFinalized => {
                "Verify that a stopped recording reached finalized semantics, starting with a staleness check."
            }
            Self::CheckPiezoStreaming => {
                "Check whether the piezo stream is producing samples, starting with a staleness check."
            }
        }
    }

    pub(super) fn body(self) -> &'static str {
        match self {
            Self::TroubleshootNoEvents => {
                "Troubleshoot a possible no-events condition. First call get_app_snapshot and check its stale flag and generation timestamps against the current time; if stale is true, treat every value as last-known and say so before drawing conclusions. Then inspect get_acquisition_diagnostics and get_camera_discovery, preserving nulls as unknown rather than zero. Never treat MCP values as calibrated force or contact timing."
            }
            Self::VerifyRecordingFinalized => {
                "Verify whether a recording actually finalized. First call get_app_snapshot and check its stale flag and generation timestamps against the current time; if stale is true, treat every value as last-known and re-check before concluding. Then call get_recording_status and only report finalized when the recording state says finalization completed after flush, MCAP finalization, sync and close; an accepted stop request alone is not finalized. Never treat MCP values as calibrated force or contact timing."
            }
            Self::CheckPiezoStreaming => {
                "Check whether the piezo stream is producing samples. First call get_app_snapshot and check its stale flag and generation timestamps against the current time; if stale is true, treat every value as last-known and re-check before concluding. Then call get_piezo_latest repeatedly and compare piezo device-clock timestamps; null fields mean no sample is available, not zero. Piezo values are uncalibrated pin millivolts on the piezo device clock, not sensor aligned. Never treat MCP values as calibrated force or contact timing."
            }
        }
    }
}

fn empty_input_schema() -> Arc<JsonObject> {
    let mut schema = JsonObject::new();
    schema.insert("type".to_string(), Value::String("object".to_string()));
    schema.insert("properties".to_string(), Value::Object(JsonObject::new()));
    schema.insert("additionalProperties".to_string(), Value::Bool(false));
    Arc::new(schema)
}

pub(super) fn tool_definition(kind: McpToolKind) -> Tool {
    let mut annotations = ToolAnnotations::new()
        .read_only(kind.read_only())
        .open_world(false);
    if kind.read_only() {
        annotations = annotations.destructive(false).idempotent(true);
    }
    Tool::new(kind.name(), kind.description(), empty_input_schema()).with_annotations(annotations)
}
