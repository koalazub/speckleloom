use crate::agent_bridge::{
    BridgeCommand, BridgeMessage, BridgeSnapshotEnvelope, BridgeTool, MAX_BRIDGE_MESSAGE_BYTES,
    socket_path_from_env,
};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ErrorCode, GetPromptRequestParams,
        GetPromptResponse, GetPromptResult, Implementation, JsonObject, ListPromptsResult,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, Prompt, PromptMessage,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, Role, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fmt::{Display, Formatter},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const MCP_SERVER_FLAG: &str = "--mcp-server";
const BRIDGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const SERVER_INSTRUCTIONS: &str = "Prophesee Capture MCP server backed by the running app supervisor state. Always check the stale flag and generation timestamps first and treat stale values as last-known. Piezo values are uncalibrated pin millivolts on the piezo device clock, not sensor aligned, and never calibrated force or contact timing. Configuration may be shadow state, which is not hardware readback. A recording stop is finalized only after flush, MCAP finalization, sync and close complete. Hardware-affecting operations go through supervisor gates in the app; this server never opens hardware and never writes files. Null means unknown and is never a fabricated zero.";
const WRITE_TOOL_SUFFIX: &str = " Routes through the in-app supervisor gates; this server never opens hardware, writes files, or bypasses interlocks, and returns the supervisor outcome verbatim.";

pub fn invocation_requests_server(args: &[OsString]) -> bool {
    args.iter().any(|arg| arg.to_str() == Some(MCP_SERVER_FLAG))
}

pub fn run() -> i32 {
    let socket_path = socket_path_from_env();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("prophesee-gpui MCP server: failed to start Tokio runtime: {error}");
            return 1;
        }
    };
    let outcome = runtime.block_on(async move {
        let server = PropheseeMcpServer::new(BridgeClient::new(socket_path));
        let service = server
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|error| error.to_string())?;
        service.waiting().await.map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    });
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("prophesee-gpui MCP server: {error}");
            1
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpToolKind {
    Read(BridgeTool),
    Write(BridgeCommand),
}

impl McpToolKind {
    const ALL: [Self; 16] = [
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

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    fn name(self) -> &'static str {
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

    fn read_only(self) -> bool {
        matches!(self, Self::Read(_))
    }

    fn description(self) -> String {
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
enum McpResourceKind {
    Snapshot,
    AcquisitionDiagnostics,
    RecordingDiagnostics,
    PiezoLatest,
    Preview,
}

impl McpResourceKind {
    const ALL: [Self; 5] = [
        Self::Snapshot,
        Self::AcquisitionDiagnostics,
        Self::RecordingDiagnostics,
        Self::PiezoLatest,
        Self::Preview,
    ];

    fn from_uri(uri: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.uri() == uri)
    }

    fn uri(self) -> &'static str {
        match self {
            Self::Snapshot => "prophesee://snapshot",
            Self::AcquisitionDiagnostics => "prophesee://diagnostics/acquisition",
            Self::RecordingDiagnostics => "prophesee://diagnostics/recording",
            Self::PiezoLatest => "prophesee://piezo/latest",
            Self::Preview => "prophesee://preview",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::AcquisitionDiagnostics => "acquisition_diagnostics",
            Self::RecordingDiagnostics => "recording_diagnostics",
            Self::PiezoLatest => "piezo_latest",
            Self::Preview => "preview",
        }
    }

    fn description(self) -> &'static str {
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

    fn bridge_tool(self) -> BridgeTool {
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
enum McpPromptKind {
    TroubleshootNoEvents,
    VerifyRecordingFinalized,
    CheckPiezoStreaming,
}

impl McpPromptKind {
    const ALL: [Self; 3] = [
        Self::TroubleshootNoEvents,
        Self::VerifyRecordingFinalized,
        Self::CheckPiezoStreaming,
    ];

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    fn name(self) -> &'static str {
        match self {
            Self::TroubleshootNoEvents => "troubleshoot_no_events",
            Self::VerifyRecordingFinalized => "verify_recording_finalized",
            Self::CheckPiezoStreaming => "check_piezo_streaming",
        }
    }

    fn description(self) -> &'static str {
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

    fn body(self) -> &'static str {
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

#[derive(Debug)]
enum BridgeError {
    SocketPathNotConfigured,
    Unreachable(String),
    Reported(String),
    Protocol(String),
}

impl BridgeError {
    fn kind(&self) -> &'static str {
        match self {
            Self::SocketPathNotConfigured => "bridge_socket_not_configured",
            Self::Unreachable(_) => "bridge_unreachable",
            Self::Reported(_) => "bridge_reported_error",
            Self::Protocol(_) => "bridge_protocol",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::SocketPathNotConfigured => {
                "agent bridge socket path is not configured".to_string()
            }
            Self::Unreachable(message) | Self::Reported(message) | Self::Protocol(message) => {
                message.clone()
            }
        }
    }

    fn tool_error_value(&self, socket_path: Option<&std::path::Path>) -> Value {
        json!({
            "error_kind": self.kind(),
            "message": self.message(),
            "socket_path": socket_path.map(|path| path.display().to_string()),
        })
    }
}

impl Display for BridgeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.kind(), self.message())
    }
}

impl std::error::Error for BridgeError {}

#[derive(Clone)]
struct BridgeClient {
    socket_path: Option<PathBuf>,
    next_id: Arc<AtomicU64>,
}

impl BridgeClient {
    fn new(socket_path: Option<PathBuf>) -> Self {
        Self {
            socket_path,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn socket_path(&self) -> Option<&std::path::Path> {
        self.socket_path.as_deref()
    }

    async fn request_tool(&self, tool: BridgeTool) -> Result<Value, BridgeError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = BridgeMessage::Request { id, tool };
        let response = self.exchange(&message).await?;
        match response {
            BridgeMessage::Response {
                id: response_id,
                result,
            } => {
                if response_id != id {
                    return Err(BridgeError::Protocol(format!(
                        "agent bridge response id {response_id} does not match request id {id}"
                    )));
                }
                let envelope = (*result).map_err(BridgeError::Reported)?;
                section_value(&envelope, tool)
            }
            _ => Err(BridgeError::Protocol(
                "agent bridge returned an unexpected message for a tool request".to_string(),
            )),
        }
    }

    async fn request_command(&self, command: BridgeCommand) -> Result<Value, BridgeError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = BridgeMessage::Command { id, command };
        let response = self.exchange(&message).await?;
        match response {
            BridgeMessage::CommandResult {
                id: response_id,
                outcome,
            } => {
                if response_id != id {
                    return Err(BridgeError::Protocol(format!(
                        "agent bridge response id {response_id} does not match request id {id}"
                    )));
                }
                if outcome.command != command {
                    return Err(BridgeError::Protocol(format!(
                        "agent bridge outcome command {:?} does not match request command {command:?}",
                        outcome.command
                    )));
                }
                serde_json::to_value(&outcome).map_err(|error| {
                    BridgeError::Protocol(format!("encode bridge command outcome: {error}"))
                })
            }
            _ => Err(BridgeError::Protocol(
                "agent bridge returned an unexpected message for a command request".to_string(),
            )),
        }
    }

    async fn exchange(&self, message: &BridgeMessage) -> Result<BridgeMessage, BridgeError> {
        let Some(socket_path) = self.socket_path.clone() else {
            return Err(BridgeError::SocketPathNotConfigured);
        };
        let request_bytes = serde_json::to_vec(message)
            .map_err(|error| BridgeError::Protocol(format!("encode bridge request: {error}")))?;
        let response: Result<BridgeMessage, BridgeError> =
            tokio::time::timeout(BRIDGE_REQUEST_TIMEOUT, async move {
                let mut stream = tokio::net::UnixStream::connect(&socket_path)
                    .await
                    .map_err(|error| {
                        BridgeError::Unreachable(format!(
                            "connect to agent bridge at {} failed: {error}",
                            socket_path.display()
                        ))
                    })?;
                let header = frame_header(request_bytes.len())?;
                stream
                    .write_all(&header)
                    .await
                    .map_err(|error| BridgeError::Unreachable(format!("write to agent bridge failed: {error}")))?;
                stream
                    .write_all(&request_bytes)
                    .await
                    .map_err(|error| BridgeError::Unreachable(format!("write to agent bridge failed: {error}")))?;
                stream.flush().await.map_err(|error| {
                    BridgeError::Unreachable(format!("flush to agent bridge failed: {error}"))
                })?;
                let mut response_header = [0_u8; 4];
                stream.read_exact(&mut response_header).await.map_err(|error| {
                    BridgeError::Unreachable(format!("read from agent bridge failed: {error}"))
                })?;
                let payload_len = u32::from_le_bytes(response_header) as usize;
                if payload_len > MAX_BRIDGE_MESSAGE_BYTES {
                    return Err(BridgeError::Protocol(format!(
                        "agent bridge frame length {payload_len} exceeds the {MAX_BRIDGE_MESSAGE_BYTES} byte bound"
                    )));
                }
                let mut payload = vec![0_u8; payload_len];
                stream.read_exact(&mut payload).await.map_err(|error| {
                    BridgeError::Unreachable(format!("read from agent bridge failed: {error}"))
                })?;
                serde_json::from_slice(&payload).map_err(|error| {
                    BridgeError::Protocol(format!("decode agent bridge response: {error}"))
                })
            })
            .await
            .map_err(|_| BridgeError::Unreachable("agent bridge request timed out".to_string()))?;
        response
    }
}

fn frame_header(payload_len: usize) -> Result<[u8; 4], BridgeError> {
    if payload_len > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(BridgeError::Protocol(format!(
            "bridge frame length {payload_len} exceeds the {MAX_BRIDGE_MESSAGE_BYTES} byte bound"
        )));
    }
    let len = u32::try_from(payload_len).map_err(|_| {
        BridgeError::Protocol(format!("bridge frame length {payload_len} is too large"))
    })?;
    Ok(len.to_le_bytes())
}

fn section_value(
    envelope: &BridgeSnapshotEnvelope,
    tool: BridgeTool,
) -> Result<Value, BridgeError> {
    let snapshot = &envelope.snapshot;
    let value = match tool {
        BridgeTool::Snapshot => serde_json::to_value(envelope),
        BridgeTool::Acquisition => serde_json::to_value(&snapshot.acquisition),
        BridgeTool::Recording => serde_json::to_value(&snapshot.recording),
        BridgeTool::Preview => serde_json::to_value(&snapshot.preview),
        BridgeTool::Piezo => serde_json::to_value(&snapshot.piezo),
        BridgeTool::Discovery => serde_json::to_value(&snapshot.discovery),
        BridgeTool::Configuration => serde_json::to_value(&snapshot.configuration),
        BridgeTool::RecentDiagnostics => serde_json::to_value(&snapshot.recent_diagnostics),
        BridgeTool::Replay => serde_json::to_value(&snapshot.replay),
        BridgeTool::HotPixel => serde_json::to_value(&snapshot.hot_pixel),
    };
    value.map_err(|error| {
        BridgeError::Protocol(format!("encode bridge section for {tool:?}: {error}"))
    })
}

fn empty_input_schema() -> Arc<JsonObject> {
    let mut schema = JsonObject::new();
    schema.insert("type".to_string(), Value::String("object".to_string()));
    schema.insert("properties".to_string(), Value::Object(JsonObject::new()));
    schema.insert("additionalProperties".to_string(), Value::Bool(false));
    Arc::new(schema)
}

fn tool_definition(kind: McpToolKind) -> Tool {
    let mut annotations = ToolAnnotations::new()
        .read_only(kind.read_only())
        .open_world(false);
    if kind.read_only() {
        annotations = annotations.destructive(false).idempotent(true);
    }
    Tool::new(kind.name(), kind.description(), empty_input_schema()).with_annotations(annotations)
}

#[derive(Clone)]
struct PropheseeMcpServer {
    bridge: BridgeClient,
}

impl PropheseeMcpServer {
    fn new(bridge: BridgeClient) -> Self {
        Self { bridge }
    }
}

impl ServerHandler for PropheseeMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_prompts()
                .enable_resources()
                .enable_tools()
                .build(),
        )
        .with_instructions(SERVER_INSTRUCTIONS)
        .with_server_info(Implementation::new(
            "prophesee-capture-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(
            McpToolKind::ALL.map(tool_definition).to_vec(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        McpToolKind::from_name(name).map(tool_definition)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let kind = McpToolKind::from_name(&request.name).ok_or_else(|| {
            McpError::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("unknown tool: {}", request.name),
                None,
            )
        })?;
        let result = match kind {
            McpToolKind::Read(tool) => match self.bridge.request_tool(tool).await {
                Ok(section) => CallToolResult::structured(section),
                Err(error) => CallToolResult::structured_error(
                    error.tool_error_value(self.bridge.socket_path()),
                ),
            },
            McpToolKind::Write(command) => match self.bridge.request_command(command).await {
                Ok(outcome) => {
                    let accepted = outcome
                        .get("accepted")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if accepted {
                        CallToolResult::structured(outcome)
                    } else {
                        CallToolResult::structured_error(outcome)
                    }
                }
                Err(error) => CallToolResult::structured_error(
                    error.tool_error_value(self.bridge.socket_path()),
                ),
            },
        };
        Ok(result.into())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(
            McpResourceKind::ALL
                .map(|kind| {
                    Resource::new(kind.uri(), kind.name())
                        .with_description(kind.description())
                        .with_mime_type("application/json")
                })
                .to_vec(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.clone();
        let kind = McpResourceKind::from_uri(&uri).ok_or_else(|| {
            McpError::resource_not_found(
                format!("unknown resource: {uri}"),
                Some(json!({ "uri": uri })),
            )
        })?;
        match self.bridge.request_tool(kind.bridge_tool()).await {
            Ok(section) => {
                let text = serde_json::to_string(&section).map_err(|error| {
                    McpError::internal_error(format!("encode resource contents: {error}"), None)
                })?;
                Ok(ReadResourceResult::new(vec![
                    ResourceContents::text(text, uri).with_mime_type("application/json"),
                ])
                .into())
            }
            Err(error) => Err(McpError::internal_error(
                error.message(),
                Some(error.tool_error_value(self.bridge.socket_path())),
            )),
        }
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult::with_all_items(
            McpPromptKind::ALL
                .map(|kind| Prompt::new(kind.name(), Some(kind.description()), None))
                .to_vec(),
        ))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let kind = McpPromptKind::from_name(&request.name).ok_or_else(|| {
            McpError::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("unknown prompt: {}", request.name),
                None,
            )
        })?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, kind.body())])
                .with_description(kind.description())
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_bridge::{
        BridgeAcquisitionSnapshot, BridgeAppSnapshot, BridgeBenchSnapshot, BridgeCommandOutcome,
        BridgeConfigurationSnapshot, BridgeHotPixelCalibrationStatus,
        BridgeHotPixelCalibrationUnavailableReason, BridgeHotPixelLifecycle,
        BridgeHotPixelSnapshot, BridgePhase, BridgePiezoPhase, BridgePiezoSnapshot,
        BridgePreviewSnapshot, BridgeReadbackMode, BridgeRecentDiagnostics, BridgeRecordingPhase,
        BridgeRecordingSnapshot, BridgeReplaySnapshot, BridgeSnapshot, BridgeSource,
        BridgeValueOrigin, BridgeVisualizationPhase, BridgeVisualizationSnapshot,
    };
    use std::collections::BTreeSet;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    const OUTCOME_MESSAGE: &str =
        "recording stop accepted; finalization is reported by get_recording_status";

    fn canned_envelope() -> BridgeSnapshotEnvelope {
        let recording = BridgeRecordingSnapshot {
            phase: Some(BridgeRecordingPhase::Recording),
            finalized: false,
            ..BridgeRecordingSnapshot::default()
        };
        let configuration = BridgeConfigurationSnapshot {
            state_available: true,
            readback_mode: Some(BridgeReadbackMode::ApplicationShadow),
            current_origin: Some(BridgeValueOrigin::ApplicationShadow),
            applied_origin: Some(BridgeValueOrigin::ApplicationShadow),
            ..BridgeConfigurationSnapshot::default()
        };
        let visualization = BridgeVisualizationSnapshot {
            phase: Some(BridgeVisualizationPhase::Connected),
            ..BridgeVisualizationSnapshot::default()
        };
        BridgeSnapshotEnvelope {
            bridge_sequence: 1,
            harvested_wall_clock_unix_ms: 1767225600000,
            snapshot_age_ms: 25,
            stale: true,
            diagnostic_sequence: Some(99),
            session_generation: Some(11),
            sensor_clock_us: Some(123),
            snapshot: BridgeSnapshot {
                app: BridgeAppSnapshot {
                    phase: BridgePhase::Running,
                    source: Some(BridgeSource::Camera),
                    camera_ready: true,
                    message: String::new(),
                    elapsed_s: 1.5,
                    total_events: 10,
                    output_bytes: 0,
                    event_rate_hz: Some(100.0),
                    completion_reason: None,
                },
                acquisition: BridgeAcquisitionSnapshot {
                    sensor_clock_us: Some(123),
                    total_events: Some(10),
                    positive_events: Some(6),
                    negative_events: Some(4),
                    total_rate_hz: Some(100.0),
                    positive_rate_hz: Some(60.0),
                    negative_rate_hz: Some(40.0),
                    backlog: None,
                    dropped_packets: None,
                    dropped_packets_available: false,
                    delivery_latency_ms: None,
                    driver_status_available: false,
                },
                recording,
                preview: BridgePreviewSnapshot {
                    sequence: Some(7),
                    fps: Some(60.0),
                    accumulation_ms: Some(50),
                    paused: false,
                    skipped_batches: None,
                    processing_ms: Some(2.5),
                    display_adjustment: None,
                    frame: None,
                },
                visualization,
                piezo: BridgePiezoSnapshot {
                    phase: Some(BridgePiezoPhase::Absent),
                    port: None,
                    samples_received: None,
                    latest: None,
                },
                configuration,
                recent_diagnostics: BridgeRecentDiagnostics {
                    session_errors: Vec::new(),
                    stderr_tail: "tail".to_string(),
                },
                replay: BridgeReplaySnapshot {
                    ready: false,
                    generation: None,
                },
                hot_pixel: BridgeHotPixelSnapshot {
                    lifecycle: BridgeHotPixelLifecycle::Idle,
                    next_generation: 1,
                    requested_generation: 0,
                    awaiting_generation: None,
                    latest_report: None,
                    calibration_status: BridgeHotPixelCalibrationStatus::Unavailable {
                        reason: BridgeHotPixelCalibrationUnavailableReason::NoBaseline,
                    },
                },
                bench: BridgeBenchSnapshot::default(),
                discovery: None,
                paint: None,
            },
        }
    }

    fn spawn_fake_bridge(socket_path: PathBuf, envelope: BridgeSnapshotEnvelope) {
        let listener = UnixListener::bind(&socket_path).expect("bind fake bridge");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let envelope = envelope.clone();
                std::thread::spawn(move || {
                    handle_fake_connection(&mut stream, &envelope);
                });
            }
        });
    }

    fn handle_fake_connection(stream: &mut UnixStream, envelope: &BridgeSnapshotEnvelope) {
        let mut header = [0_u8; 4];
        if stream.read_exact(&mut header).is_err() {
            return;
        }
        let len = u32::from_le_bytes(header) as usize;
        let mut payload = vec![0_u8; len];
        if stream.read_exact(&mut payload).is_err() {
            return;
        }
        let Ok(message): Result<BridgeMessage, _> = serde_json::from_slice(&payload) else {
            return;
        };
        let response = match message {
            BridgeMessage::Request { id, .. } => BridgeMessage::Response {
                id,
                result: Box::new(Ok(envelope.clone())),
            },
            BridgeMessage::Command { id, command } => BridgeMessage::CommandResult {
                id,
                outcome: BridgeCommandOutcome {
                    command,
                    accepted: true,
                    message: OUTCOME_MESSAGE.to_string(),
                },
            },
            BridgeMessage::Response { id, .. } | BridgeMessage::CommandResult { id, .. } => {
                BridgeMessage::Response {
                    id,
                    result: Box::new(Err("unexpected message direction".to_string())),
                }
            }
        };
        let Ok(bytes) = serde_json::to_vec(&response) else {
            return;
        };
        let Ok(header) = frame_header(bytes.len()) else {
            return;
        };
        let _ = stream.write_all(&header);
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
    }

    #[test]
    fn prompt_names_and_bodies_carry_stale_and_calibration_guards() {
        let expected = [
            "troubleshoot_no_events",
            "verify_recording_finalized",
            "check_piezo_streaming",
        ];
        assert_eq!(McpPromptKind::ALL.len(), 3);
        for name in expected {
            let kind = McpPromptKind::from_name(name).expect("known prompt");
            assert_eq!(kind.name(), name);
            assert!(
                kind.body().contains("stale"),
                "{name} body lacks stale check"
            );
            assert!(
                kind.body().contains("calibrated force"),
                "{name} body lacks calibrated force guard"
            );
        }
        assert_eq!(McpPromptKind::from_name("unknown"), None);
    }

    #[test]
    fn write_tool_descriptions_carry_supervisor_gate_wording() {
        for kind in McpToolKind::ALL {
            if kind.read_only() {
                continue;
            }
            let description = kind.description();
            assert!(
                description.contains("supervisor gates"),
                "{} description lacks supervisor gate wording",
                kind.name()
            );
        }
        let piezo = McpToolKind::Read(BridgeTool::Piezo).description();
        assert!(piezo.contains("uncalibrated pin millivolts"));
        assert!(piezo.contains("piezo device clock"));
        assert!(piezo.contains("not sensor aligned"));
        let configuration = McpToolKind::Read(BridgeTool::Configuration).description();
        assert!(configuration.contains("shadow"));
        assert!(configuration.contains("not hardware readback"));
        let recording = McpToolKind::Read(BridgeTool::Recording).description();
        assert!(recording.contains("finalized only after"));
        let stop = McpToolKind::Write(BridgeCommand::StopRecording).description();
        assert!(stop.contains("finalized only after"));
    }

    #[test]
    fn invocation_flag_detection() {
        let args = vec![
            OsString::from("prophesee-gpui"),
            OsString::from(MCP_SERVER_FLAG),
        ];
        assert!(invocation_requests_server(&args));
        assert!(!invocation_requests_server(&[OsString::from(
            "prophesee-gpui"
        )]));
        assert!(!invocation_requests_server(&[OsString::from("--mcp")]));
    }

    #[test]
    fn section_values_preserve_nulls_and_shadow_origin() {
        let envelope = canned_envelope();
        let snapshot = section_value(&envelope, BridgeTool::Snapshot).expect("snapshot section");
        assert_eq!(
            snapshot,
            serde_json::to_value(&envelope).expect("envelope value")
        );
        assert_eq!(snapshot["stale"], json!(true));

        let piezo = section_value(&envelope, BridgeTool::Piezo).expect("piezo section");
        assert_eq!(piezo["phase"], json!("Absent"));
        assert_eq!(piezo["latest"], Value::Null);
        assert_eq!(piezo["samples_received"], Value::Null);
        assert_eq!(piezo["port"], Value::Null);

        let discovery = section_value(&envelope, BridgeTool::Discovery).expect("discovery section");
        assert_eq!(discovery, Value::Null);

        let configuration =
            section_value(&envelope, BridgeTool::Configuration).expect("configuration section");
        assert_eq!(configuration["current_origin"], json!("ApplicationShadow"));
        assert_eq!(configuration["readback_mode"], json!("ApplicationShadow"));

        let acquisition =
            section_value(&envelope, BridgeTool::Acquisition).expect("acquisition section");
        assert_eq!(acquisition["backlog"], Value::Null);
        assert_eq!(acquisition["dropped_packets"], Value::Null);
    }

    async fn serve_test_pair(
        handler: PropheseeMcpServer,
    ) -> (
        rmcp::service::RunningService<rmcp::RoleClient, ()>,
        tokio::task::JoinHandle<
            rmcp::service::RunningService<rmcp::RoleServer, PropheseeMcpServer>,
        >,
    ) {
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let server_handle = tokio::spawn(async move {
            handler
                .serve(server_io)
                .await
                .expect("in-process MCP server initializes")
        });
        let client = ().serve(client_io).await.expect("client initializes");
        (client, server_handle)
    }

    async fn shutdown_test_pair(
        mut client: rmcp::service::RunningService<rmcp::RoleClient, ()>,
        server_handle: tokio::task::JoinHandle<
            rmcp::service::RunningService<rmcp::RoleServer, PropheseeMcpServer>,
        >,
    ) {
        let _ = client.close().await;
        let server = tokio::time::timeout(Duration::from_secs(5), server_handle)
            .await
            .expect("server task finishes")
            .expect("server task joins");
        let _ = server.cancel().await;
    }

    #[tokio::test]
    async fn mcp_round_trip_tools_resources_and_prompts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("bridge.sock");
        let envelope = canned_envelope();
        spawn_fake_bridge(socket_path.clone(), envelope.clone());
        let handler = PropheseeMcpServer::new(BridgeClient::new(Some(socket_path)));
        let (client, server_handle) = serve_test_pair(handler).await;

        let tools = client.list_all_tools().await.expect("list tools");
        assert_eq!(tools.len(), 16);
        let tool_names: BTreeSet<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        for kind in McpToolKind::ALL {
            assert!(
                tool_names.contains(kind.name()),
                "missing tool {}",
                kind.name()
            );
        }

        let snapshot = client
            .call_tool(CallToolRequestParams::new("get_app_snapshot"))
            .await
            .expect("call snapshot");
        assert_eq!(snapshot.is_error, Some(false));
        assert_eq!(
            snapshot.structured_content,
            Some(serde_json::to_value(&envelope).expect("envelope value"))
        );

        let piezo = client
            .call_tool(CallToolRequestParams::new("get_piezo_latest"))
            .await
            .expect("call piezo");
        assert_eq!(piezo.is_error, Some(false));
        let piezo_value = piezo.structured_content.expect("piezo structured content");
        assert_eq!(piezo_value["phase"], json!("Absent"));
        assert_eq!(piezo_value["latest"], Value::Null);

        let discovery = client
            .call_tool(CallToolRequestParams::new("get_camera_discovery"))
            .await
            .expect("call discovery");
        assert_eq!(discovery.is_error, Some(false));
        assert_eq!(discovery.structured_content, None);
        let discovery_text = discovery.content[0]
            .as_text()
            .expect("discovery text content")
            .text
            .clone();
        let discovery_parsed: Value =
            serde_json::from_str(&discovery_text).expect("discovery text is JSON");
        assert_eq!(discovery_parsed, Value::Null);

        let configuration = client
            .call_tool(CallToolRequestParams::new("get_device_configuration"))
            .await
            .expect("call configuration");
        assert_eq!(configuration.is_error, Some(false));
        let configuration_value = configuration
            .structured_content
            .expect("configuration structured content");
        assert_eq!(
            configuration_value["current_origin"],
            json!("ApplicationShadow")
        );

        let expected_outcome = BridgeCommandOutcome {
            command: BridgeCommand::StopRecording,
            accepted: true,
            message: OUTCOME_MESSAGE.to_string(),
        };
        let stop = client
            .call_tool(CallToolRequestParams::new("stop_recording"))
            .await
            .expect("call stop recording");
        assert_eq!(stop.is_error, Some(false));
        assert_eq!(
            stop.structured_content,
            Some(serde_json::to_value(&expected_outcome).expect("outcome value"))
        );

        let resources = client.list_all_resources().await.expect("list resources");
        assert_eq!(resources.len(), 5);
        let resource_uris: BTreeSet<&str> = resources
            .iter()
            .map(|resource| resource.uri.as_str())
            .collect();
        for kind in McpResourceKind::ALL {
            assert!(
                resource_uris.contains(kind.uri()),
                "missing resource {}",
                kind.uri()
            );
        }

        let piezo_resource = client
            .read_resource(ReadResourceRequestParams::new("prophesee://piezo/latest"))
            .await
            .expect("read piezo resource");
        assert_eq!(piezo_resource.contents.len(), 1);
        let text = match &piezo_resource.contents[0] {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            other => panic!("expected text resource contents, got {other:?}"),
        };
        let parsed: Value = serde_json::from_str(&text).expect("resource text is JSON");
        assert_eq!(parsed["latest"], Value::Null);
        assert_eq!(parsed["phase"], json!("Absent"));

        let prompts = client.list_all_prompts().await.expect("list prompts");
        assert_eq!(prompts.len(), 3);
        let fetched = client
            .get_prompt(GetPromptRequestParams::new("troubleshoot_no_events"))
            .await
            .expect("get prompt");
        assert_eq!(fetched.messages.len(), 1);
        let prompt_text = fetched.messages[0]
            .content
            .as_text()
            .expect("prompt text content")
            .text
            .clone();
        assert!(prompt_text.contains("stale"));
        assert!(prompt_text.contains("calibrated force"));

        shutdown_test_pair(client, server_handle).await;
    }

    #[tokio::test]
    async fn unreachable_bridge_yields_typed_tool_error_and_server_stays_alive() {
        let missing_path = Path::new("/nonexistent/prophesee-bridge.sock").to_path_buf();
        let handler = PropheseeMcpServer::new(BridgeClient::new(Some(missing_path.clone())));
        let (client, server_handle) = serve_test_pair(handler).await;

        let tools = client.list_all_tools().await.expect("list tools");
        assert_eq!(tools.len(), 16);

        for name in ["get_app_snapshot", "get_piezo_latest", "pause_preview"] {
            let result = client
                .call_tool(CallToolRequestParams::new(name))
                .await
                .expect("tool call returns a result");
            assert_eq!(result.is_error, Some(true), "{name}");
            let structured = result.structured_content.expect("structured error content");
            assert_eq!(
                structured["error_kind"],
                json!("bridge_unreachable"),
                "{name}"
            );
            assert_eq!(
                structured["socket_path"],
                json!(missing_path.display().to_string()),
                "{name}"
            );
        }

        shutdown_test_pair(client, server_handle).await;
    }
}
