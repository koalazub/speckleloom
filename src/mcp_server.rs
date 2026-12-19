mod bridge_protocol;

use crate::agent_bridge::socket_path_from_env;
use crate::rune_app::bridge::{AgentCommand, AgentReadTool, AgentWireMessage};
use anyhow::Context;
use app_service_core::ServiceCommand;
use app_service_core::bridge::{BridgeIntentError, BridgeReadTool, BridgeToolCall, BridgeToolKind};
use bridge_protocol::{
    BridgeCommandReply, BridgeError, command_reply, decode_command_response, decode_response,
    decode_tool_response, encode_request, frame_header, response_payload_len, section_value,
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
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) const MCP_SERVER_FLAG: &str = "--mcp-server";
const BRIDGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const SERVER_INSTRUCTIONS: &str = "Prophesee Capture MCP server backed by the running app supervisor state. Always check the stale flag and generation timestamps first and treat stale values as last-known. Piezo values are uncalibrated pin millivolts on the piezo device clock, not sensor aligned, and never calibrated force or contact timing. Configuration may be shadow state, which is not hardware readback. A recording stop is finalized only after flush, MCAP finalization, sync and close complete. Hardware-affecting operations go through supervisor gates in the app; this server never opens hardware and never writes files. Null means unknown and is never a fabricated zero.";

fn empty_input_schema() -> Arc<JsonObject> {
    let mut schema = JsonObject::new();
    schema.insert("type".to_string(), Value::String("object".to_string()));
    schema.insert("properties".to_string(), Value::Object(JsonObject::new()));
    schema.insert("additionalProperties".to_string(), Value::Bool(false));
    Arc::new(schema)
}

fn tool_definition(kind: BridgeToolKind) -> Tool {
    let mut annotations = ToolAnnotations::new()
        .read_only(kind.read_only())
        .open_world(false);
    if kind.read_only() {
        annotations = annotations.destructive(false).idempotent(true);
    }
    Tool::new(kind.name(), kind.description(), empty_input_schema()).with_annotations(annotations)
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

    fn read_tool(self) -> BridgeReadTool {
        match self {
            Self::Snapshot => BridgeReadTool::Snapshot,
            Self::AcquisitionDiagnostics => BridgeReadTool::Acquisition,
            Self::RecordingDiagnostics => BridgeReadTool::Recording,
            Self::PiezoLatest => BridgeReadTool::Piezo,
            Self::Preview => BridgeReadTool::Preview,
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

pub(crate) fn invocation_requests_server(args: &[OsString]) -> bool {
    args.iter().any(|arg| arg.to_str() == Some(MCP_SERVER_FLAG))
}

pub(crate) fn run() -> i32 {
    let socket_path = socket_path_from_env();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("prophesee-capture MCP server: failed to start Tokio runtime: {error}");
            return 1;
        }
    };
    let outcome = runtime.block_on(async move {
        let server = PropheseeMcpServer::new(BridgeClient::new(socket_path));
        let service = server
            .serve(rmcp::transport::stdio())
            .await
            .context("start MCP server stdio service")?;
        service
            .waiting()
            .await
            .context("wait for MCP server shutdown")?;
        Ok::<(), anyhow::Error>(())
    });
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("prophesee-capture MCP server: {error:#}");
            1
        }
    }
}

#[derive(Clone)]
enum BridgeEndpoint {
    Configured(PathBuf),
    Unconfigured,
}

impl BridgeEndpoint {
    fn path(&self) -> Option<&std::path::Path> {
        match self {
            Self::Configured(path) => Some(path),
            Self::Unconfigured => None,
        }
    }
}

#[derive(Clone)]
struct BridgeClient {
    endpoint: BridgeEndpoint,
    next_id: Arc<AtomicU64>,
}

impl BridgeClient {
    fn new(socket_path: Option<PathBuf>) -> Self {
        Self {
            endpoint: socket_path.map_or(BridgeEndpoint::Unconfigured, BridgeEndpoint::Configured),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn socket_path(&self) -> Option<&std::path::Path> {
        self.endpoint.path()
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn request<T>(
        &self,
        id: u64,
        message: AgentWireMessage,
        decode: impl FnOnce(AgentWireMessage, u64) -> Result<T, BridgeError>,
    ) -> Result<T, BridgeError> {
        let response = self.exchange(&message).await?;
        decode(response, id)
    }

    async fn request_tool(&self, tool: BridgeReadTool) -> Result<Value, BridgeError> {
        let wire_tool = AgentReadTool::from_core(tool);
        let id = self.next_request_id();
        let message = AgentWireMessage::Request {
            id,
            tool: wire_tool,
        };
        self.request(id, message, |response, request_id| {
            let envelope = decode_tool_response(response, request_id)?;
            section_value(&envelope, wire_tool)
        })
        .await
    }

    async fn request_command(
        &self,
        command: ServiceCommand,
    ) -> Result<BridgeCommandReply, BridgeError> {
        let wire_command = AgentCommand::from_core(command);
        let id = self.next_request_id();
        let message = AgentWireMessage::Command {
            id,
            command: wire_command,
            destination: None,
        };
        let outcome = self
            .request(id, message, |response, request_id| {
                decode_command_response(response, request_id, wire_command)
            })
            .await?;
        command_reply(outcome)
    }

    async fn exchange(&self, message: &AgentWireMessage) -> Result<AgentWireMessage, BridgeError> {
        let Some(socket_path) = self.endpoint.path() else {
            return Err(BridgeError::SocketPathNotConfigured);
        };
        let request_bytes = encode_request(message)?;
        tokio::time::timeout(BRIDGE_REQUEST_TIMEOUT, async move {
            let mut stream = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|source| BridgeError::connection(socket_path, source))?;
            let header = frame_header(request_bytes.len())?;
            stream
                .write_all(&header)
                .await
                .map_err(|source| BridgeError::operation("write to agent bridge", source))?;
            stream
                .write_all(&request_bytes)
                .await
                .map_err(|source| BridgeError::operation("write to agent bridge", source))?;
            stream
                .flush()
                .await
                .map_err(|source| BridgeError::operation("flush to agent bridge", source))?;
            let mut response_header = [0_u8; 4];
            stream
                .read_exact(&mut response_header)
                .await
                .map_err(|source| BridgeError::operation("read from agent bridge", source))?;
            let payload_len = response_payload_len(response_header)?;
            let mut payload = vec![0_u8; payload_len];
            stream
                .read_exact(&mut payload)
                .await
                .map_err(|source| BridgeError::operation("read from agent bridge", source))?;
            decode_response(&payload)
        })
        .await
        .map_err(|source| BridgeError::TimedOut {
            timeout: BRIDGE_REQUEST_TIMEOUT,
            source,
        })?
    }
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
            BridgeToolKind::ALL.map(tool_definition).to_vec(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        BridgeToolKind::from_name(name).map(tool_definition)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let call = match BridgeToolCall::parse(&request.name, None) {
            Ok(parsed) => parsed,
            Err(error) => {
                let (code, message) = match error {
                    BridgeIntentError::UnknownTool => (
                        ErrorCode::METHOD_NOT_FOUND,
                        format!("unknown tool: {}", request.name),
                    ),
                    BridgeIntentError::UnexpectedDestination
                    | BridgeIntentError::InvalidDestination { .. } => {
                        (ErrorCode::INVALID_PARAMS, error.to_string())
                    }
                };
                return Err(McpError::new(code, message, None));
            }
        };
        let result = match call {
            BridgeToolCall::Read(tool) => match self.bridge.request_tool(tool).await {
                Ok(section) => CallToolResult::structured(section),
                Err(error) => CallToolResult::structured_error(
                    error.tool_error_value(self.bridge.socket_path()),
                ),
            },
            BridgeToolCall::Command { command, .. } => {
                match self.bridge.request_command(command).await {
                    Ok(reply) => {
                        if reply.accepted {
                            CallToolResult::structured(reply.structured)
                        } else {
                            CallToolResult::structured_error(reply.structured)
                        }
                    }
                    Err(error) => CallToolResult::structured_error(
                        error.tool_error_value(self.bridge.socket_path()),
                    ),
                }
            }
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
        let Some(kind) = McpResourceKind::from_uri(&uri) else {
            return Err(McpError::resource_not_found(
                format!("unknown resource: {uri}"),
                Some(json!({ "uri": uri })),
            ));
        };
        match self.bridge.request_tool(kind.read_tool()).await {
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
        let Some(kind) = McpPromptKind::from_name(&request.name) else {
            return Err(McpError::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("unknown prompt: {}", request.name),
                None,
            ));
        };
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, kind.body())])
                .with_description(kind.description())
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::bridge_protocol::{frame_header, section_value};
    use super::*;
    use crate::rune_app::bridge::{
        AgentAcquisitionSection, AgentAppSection, AgentBenchSection, AgentCommandOutcome,
        AgentConfigurationSection, AgentHotPixelSection, AgentPiezoSection, AgentPreviewSection,
        AgentRecentDiagnostics, AgentRecordingSection, AgentReplaySection, AgentSnapshot,
        AgentSnapshotEnvelope, AgentVisualizationSection,
    };
    use app_service_core::ServiceCommand;
    use app_service_core::bridge::{BridgeReadTool, BridgeToolKind};
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    const OUTCOME_MESSAGE: &str =
        "recording stop accepted; finalization is reported by get_recording_status";

    fn canned_envelope() -> AgentSnapshotEnvelope {
        AgentSnapshotEnvelope {
            bridge_sequence: 1,
            harvested_wall_clock_unix_ms: 1767225600000,
            snapshot_age_ms: 25,
            stale: true,
            diagnostic_sequence: Some(99),
            session_generation: Some(11),
            sensor_clock_us: Some(123),
            snapshot: AgentSnapshot {
                app: AgentAppSection {
                    phase: "running".to_owned(),
                    source: Some("camera".to_owned()),
                    message: String::new(),
                    session_generation: Some(11),
                },
                acquisition: AgentAcquisitionSection {
                    diagnostic_sequence: Some(99),
                    session_generation: Some(11),
                    sensor_clock_us: Some(123),
                    total_events: Some(10),
                    total_rate_hz: Some(100.0),
                    backlog: None,
                    dropped_packets: None,
                    driver_status_available: false,
                },
                recording: AgentRecordingSection {
                    phase: Some("recording".to_owned()),
                    path: None,
                    finalized: false,
                    bytes_written: None,
                    events_written: Some(10),
                    triggers_written: None,
                    raw_evidence_path: None,
                    raw_evidence_finalized: false,
                    derived_mcap_finalized: false,
                    error: None,
                },
                preview: AgentPreviewSection {
                    sequence: Some(7),
                    paused: Some(false),
                    fps: Some(60.0),
                    accumulation_ms: Some(50),
                    latest_frame_sequence: None,
                    latest_frame_sensor_clock_us: None,
                },
                visualization: AgentVisualizationSection {
                    phase: Some("connected".to_owned()),
                    error: None,
                },
                piezo: AgentPiezoSection { available: false },
                configuration: AgentConfigurationSection {
                    revision: 4,
                    capabilities_available: true,
                },
                recent_diagnostics: AgentRecentDiagnostics {
                    session_errors: Vec::new(),
                },
                replay: AgentReplaySection {
                    ready: false,
                    generation: None,
                },
                hot_pixel: AgentHotPixelSection { available: false },
                bench: AgentBenchSection { available: false },
                discovery: None,
                paint: None,
            },
        }
    }

    fn spawn_fake_bridge(socket_path: PathBuf, envelope: AgentSnapshotEnvelope) {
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

    fn spawn_closed_bridge(socket_path: PathBuf) {
        let listener = UnixListener::bind(&socket_path).expect("bind closed fake bridge");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    continue;
                };
                std::thread::spawn(move || {
                    handle_closed_connection(&mut stream);
                });
            }
        });
    }

    fn handle_closed_connection(stream: &mut UnixStream) {
        let mut header = [0_u8; 4];
        if stream.read_exact(&mut header).is_err() {
            return;
        }
        let len = u32::from_le_bytes(header) as usize;
        let mut payload = vec![0_u8; len];
        if stream.read_exact(&mut payload).is_err() {
            return;
        }
        let Ok(message): Result<AgentWireMessage, _> = serde_json::from_slice(&payload) else {
            return;
        };
        let response = match message {
            AgentWireMessage::Request { id, .. } => AgentWireMessage::Response {
                id,
                result: Box::new(Err("bridge closed".to_string())),
            },
            AgentWireMessage::Command { id, command, .. } => AgentWireMessage::CommandResult {
                id,
                outcome: AgentCommandOutcome {
                    command,
                    accepted: false,
                    message: app_service_core::bridge::QueueRejection::Closed
                        .message()
                        .to_string(),
                },
            },
            AgentWireMessage::Response { id, .. } | AgentWireMessage::CommandResult { id, .. } => {
                AgentWireMessage::Response {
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
        if let Err(error) = stream.write_all(&header) {
            eprintln!("closed bridge fake header write failed: {error}");
            return;
        }
        if let Err(error) = stream.write_all(&bytes) {
            eprintln!("closed bridge fake body write failed: {error}");
            return;
        }
        if let Err(error) = stream.flush() {
            eprintln!("closed bridge fake flush failed: {error}");
        }
    }

    fn tool_result_value(result: &rmcp::model::CallToolResult) -> Value {
        if let Some(value) = &result.structured_content {
            return value.clone();
        }
        let text = result.content[0]
            .as_text()
            .expect("tool result text content")
            .text
            .clone();
        serde_json::from_str(&text).expect("tool result text is JSON")
    }

    fn handle_fake_connection(stream: &mut UnixStream, envelope: &AgentSnapshotEnvelope) {
        let mut header = [0_u8; 4];
        if stream.read_exact(&mut header).is_err() {
            return;
        }
        let len = u32::from_le_bytes(header) as usize;
        let mut payload = vec![0_u8; len];
        if stream.read_exact(&mut payload).is_err() {
            return;
        }
        let Ok(message): Result<AgentWireMessage, _> = serde_json::from_slice(&payload) else {
            return;
        };
        let response = match message {
            AgentWireMessage::Request { id, .. } => AgentWireMessage::Response {
                id,
                result: Box::new(Ok(envelope.clone())),
            },
            AgentWireMessage::Command { id, command, .. } => AgentWireMessage::CommandResult {
                id,
                outcome: AgentCommandOutcome {
                    command,
                    accepted: true,
                    message: OUTCOME_MESSAGE.to_string(),
                },
            },
            AgentWireMessage::Response { id, .. } | AgentWireMessage::CommandResult { id, .. } => {
                AgentWireMessage::Response {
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
        if let Err(error) = stream.write_all(&header) {
            eprintln!("fake bridge header write failed: {error}");
            return;
        }
        if let Err(error) = stream.write_all(&bytes) {
            eprintln!("fake bridge body write failed: {error}");
            return;
        }
        if let Err(error) = stream.flush() {
            eprintln!("fake bridge flush failed: {error}");
        }
    }

    #[test]
    fn prompt_kinds_round_trip_unique_names_and_keep_bodies_available() {
        let mut names = BTreeSet::new();
        for kind in McpPromptKind::ALL {
            let name = kind.name();
            assert!(names.insert(name), "duplicate prompt name {name}");
            assert_eq!(McpPromptKind::from_name(name), Some(kind));
            let body = kind.body();
            assert!(!body.is_empty());
            assert!(body.contains("stale flag"));
            assert!(body.contains("calibrated force or contact timing"));
        }
        assert_eq!(McpPromptKind::ALL.len(), 3);
        assert_eq!(McpPromptKind::from_name("unknown"), None);
    }

    #[test]
    fn tool_definitions_preserve_schema_annotations_and_core_descriptions() {
        let expected_schema = json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        });
        assert_eq!(
            serde_json::to_value(empty_input_schema().as_ref()).expect("schema value"),
            expected_schema
        );
        assert_eq!(BridgeToolKind::ALL.len(), 16);
        for kind in BridgeToolKind::ALL {
            let tool = tool_definition(kind);
            assert_eq!(tool.name.to_string(), kind.name());
            let description = kind.description();
            assert_eq!(tool.description.as_deref(), Some(description.as_str()));
            assert_eq!(
                serde_json::to_value(tool.input_schema.as_ref()).expect("tool schema value"),
                expected_schema
            );
            let annotations = tool.annotations.as_ref().expect("tool annotations");
            assert_eq!(annotations.read_only_hint, Some(kind.read_only()));
            assert_eq!(annotations.open_world_hint, Some(false));
            if kind.read_only() {
                assert_eq!(annotations.destructive_hint, Some(false));
                assert_eq!(annotations.idempotent_hint, Some(true));
            } else {
                assert_eq!(annotations.destructive_hint, None);
                assert_eq!(annotations.idempotent_hint, None);
            }
        }
        let handler = PropheseeMcpServer::new(BridgeClient::new(None));
        for kind in BridgeToolKind::ALL {
            assert_eq!(
                rmcp::ServerHandler::get_tool(&handler, kind.name())
                    .expect("known tool definition")
                    .name
                    .to_string(),
                kind.name()
            );
        }
        assert!(rmcp::ServerHandler::get_tool(&handler, "unknown").is_none());
    }

    #[test]
    fn invocation_flag_detection() {
        let args = vec![
            OsString::from("prophesee-capture"),
            OsString::from(MCP_SERVER_FLAG),
        ];
        assert!(invocation_requests_server(&args));
        assert!(!invocation_requests_server(&[OsString::from(
            "prophesee-capture"
        )]));
        assert!(!invocation_requests_server(&[OsString::from("--mcp")]));
    }

    #[test]
    fn section_values_preserve_nulls_and_rune_agent_fields() {
        let envelope = canned_envelope();
        let snapshot = section_value(&envelope, AgentReadTool::Snapshot).expect("snapshot section");
        assert_eq!(
            snapshot,
            serde_json::to_value(&envelope).expect("envelope value")
        );
        assert_eq!(snapshot["stale"], json!(true));
        assert_eq!(snapshot["snapshot"]["app"]["phase"], json!("running"));
        assert_eq!(snapshot["snapshot"]["app"]["session_generation"], json!(11));
        assert_eq!(
            snapshot["snapshot"]["recording"]["phase"],
            json!("recording")
        );

        let piezo = section_value(&envelope, AgentReadTool::Piezo).expect("piezo section");
        assert_eq!(piezo, json!({ "available": false }));

        let discovery =
            section_value(&envelope, AgentReadTool::Discovery).expect("discovery section");
        assert_eq!(discovery, Value::Null);

        let configuration =
            section_value(&envelope, AgentReadTool::Configuration).expect("configuration section");
        assert_eq!(configuration["revision"], json!(4));
        assert_eq!(configuration["capabilities_available"], json!(true));

        let acquisition =
            section_value(&envelope, AgentReadTool::Acquisition).expect("acquisition section");
        assert_eq!(acquisition["backlog"], Value::Null);
        assert_eq!(acquisition["dropped_packets"], Value::Null);
        assert_eq!(acquisition["total_events"], json!(10));
    }

    #[test]
    fn rune_agent_wire_schema_round_trips_through_mcp_protocol() {
        let envelope = canned_envelope();
        let response = AgentWireMessage::Response {
            id: 3,
            result: Box::new(Ok(envelope.clone())),
        };
        let bytes = serde_json::to_vec(&response).expect("encode rune response");
        let text = String::from_utf8(bytes.clone()).expect("response utf8");
        assert!(text.contains("\"kind\":\"response\""));
        assert!(text.contains("\"phase\":\"running\""));
        assert!(!text.contains("\"phase\":\"Running\""));
        let decoded = decode_response(&bytes).expect("decode rune response");
        let tool_envelope = decode_tool_response(decoded, 3).expect("decode tool envelope");
        assert_eq!(tool_envelope, envelope);
        assert_eq!(tool_envelope.snapshot.app.phase, "running");
        assert_eq!(tool_envelope.session_generation, Some(11));
        assert_eq!(
            tool_envelope.snapshot.acquisition.diagnostic_sequence,
            Some(99)
        );

        let legacy_command = br#"{"kind":"command","id":5,"command":"StartRecording"}"#;
        let decoded: AgentWireMessage =
            serde_json::from_slice(legacy_command).expect("command without destination");
        assert_eq!(
            decoded,
            AgentWireMessage::Command {
                id: 5,
                command: AgentCommand::StartRecording,
                destination: None,
            }
        );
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
        if let Err(error) = client.close().await {
            eprintln!("MCP test client close failed: {error:?}");
        }
        let server = tokio::time::timeout(Duration::from_secs(5), server_handle)
            .await
            .expect("server task finishes")
            .expect("server task joins");
        if let Err(error) = server.cancel().await {
            eprintln!("MCP test server cancel failed: {error:?}");
        }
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
        assert_eq!(tools.len(), BridgeToolKind::ALL.len());
        let tool_names: BTreeSet<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        for kind in BridgeToolKind::ALL {
            assert!(
                tool_names.contains(kind.name()),
                "missing tool {}",
                kind.name()
            );
        }

        for read_tool in BridgeReadTool::ALL {
            let result = client
                .call_tool(CallToolRequestParams::new(read_tool.name()))
                .await
                .expect("read tool call");
            assert_eq!(result.is_error, Some(false), "{}", read_tool.name());
            let expected = section_value(&envelope, AgentReadTool::from_core(read_tool))
                .expect("expected read tool section");
            assert_eq!(tool_result_value(&result), expected, "{}", read_tool.name());
            if read_tool == BridgeReadTool::Snapshot {
                assert_eq!(tool_result_value(&result)["stale"], json!(true));
            }
        }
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

        for command in ServiceCommand::ALL {
            let result = client
                .call_tool(CallToolRequestParams::new(command.tool_name()))
                .await
                .expect("write tool call");
            assert_eq!(result.is_error, Some(false), "{}", command.tool_name());
            let expected = AgentCommandOutcome {
                command: AgentCommand::from_core(command),
                accepted: true,
                message: OUTCOME_MESSAGE.to_string(),
            };
            assert_eq!(
                result.structured_content,
                Some(serde_json::to_value(&expected).expect("outcome value")),
                "{}",
                command.tool_name()
            );
        }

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
        assert_eq!(parsed, json!({ "available": false }));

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
        assert_eq!(tools.len(), BridgeToolKind::ALL.len());

        for kind in BridgeToolKind::ALL {
            let name = kind.name();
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

    #[tokio::test]
    async fn unknown_tool_and_malformed_arguments_keep_protocol_errors_and_routing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("bridge.sock");
        let envelope = canned_envelope();
        spawn_fake_bridge(socket_path.clone(), envelope.clone());
        let handler = PropheseeMcpServer::new(BridgeClient::new(Some(socket_path)));
        let (client, server_handle) = serve_test_pair(handler).await;

        for name in ["unknown_tool", "get_app_snapshot ", "start", ""] {
            let error = client
                .call_tool(CallToolRequestParams::new(name))
                .await
                .expect_err("unknown tool rejected");
            match error {
                rmcp::service::ServiceError::McpError(error) => {
                    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);
                    assert_eq!(error.message.to_string(), format!("unknown tool: {name}"));
                    assert_eq!(error.data, None);
                }
                other => panic!("expected MCP error, got {other:?}"),
            }
        }

        let malformed_arguments_value = json!({
            "destination": "trial",
            "unexpected": [1, 2],
        });
        let malformed_arguments = malformed_arguments_value
            .as_object()
            .expect("argument object")
            .clone();
        let read_result = client
            .call_tool(
                CallToolRequestParams::new("get_app_snapshot")
                    .with_arguments(malformed_arguments.clone()),
            )
            .await
            .expect("read tool call");
        assert_eq!(read_result.is_error, Some(false));
        assert_eq!(
            tool_result_value(&read_result),
            serde_json::to_value(&envelope).expect("envelope value")
        );

        let write_result = client
            .call_tool(
                CallToolRequestParams::new("stop_recording").with_arguments(malformed_arguments),
            )
            .await
            .expect("write tool call");
        assert_eq!(write_result.is_error, Some(false));
        let outcome = write_result
            .structured_content
            .expect("structured command outcome");
        assert_eq!(outcome["command"], json!("StopRecording"));
        assert_eq!(outcome["accepted"], json!(true));

        shutdown_test_pair(client, server_handle).await;
    }

    #[tokio::test]
    async fn stale_bridge_envelope_preserves_stale_flag_and_generation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("bridge.sock");
        let envelope = canned_envelope();
        assert!(envelope.stale);
        spawn_fake_bridge(socket_path.clone(), envelope);
        let handler = PropheseeMcpServer::new(BridgeClient::new(Some(socket_path)));
        let (client, server_handle) = serve_test_pair(handler).await;

        let snapshot = client
            .call_tool(CallToolRequestParams::new("get_app_snapshot"))
            .await
            .expect("snapshot tool call");
        assert_eq!(snapshot.is_error, Some(false));
        let value = tool_result_value(&snapshot);
        assert_eq!(value["stale"], json!(true));
        assert_eq!(value["bridge_sequence"], json!(1));
        assert_eq!(value["session_generation"], json!(11));

        shutdown_test_pair(client, server_handle).await;
    }

    #[tokio::test]
    async fn closed_bridge_preserves_typed_error_shapes_for_every_tool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("bridge.sock");
        spawn_closed_bridge(socket_path.clone());
        let handler = PropheseeMcpServer::new(BridgeClient::new(Some(socket_path.clone())));
        let (client, server_handle) = serve_test_pair(handler).await;

        for read_tool in BridgeReadTool::ALL {
            let result = client
                .call_tool(CallToolRequestParams::new(read_tool.name()))
                .await
                .expect("read tool call");
            assert_eq!(result.is_error, Some(true), "{}", read_tool.name());
            let structured = result.structured_content.expect("structured error");
            assert_eq!(structured["error_kind"], json!("bridge_reported_error"));
            assert_eq!(structured["message"], json!("bridge closed"));
            assert_eq!(
                structured["socket_path"],
                json!(socket_path.display().to_string())
            );
        }
        for command in ServiceCommand::ALL {
            let result = client
                .call_tool(CallToolRequestParams::new(command.tool_name()))
                .await
                .expect("write tool call");
            assert_eq!(result.is_error, Some(true), "{}", command.tool_name());
            let expected = AgentCommandOutcome {
                command: AgentCommand::from_core(command),
                accepted: false,
                message: app_service_core::bridge::QueueRejection::Closed
                    .message()
                    .to_string(),
            };
            assert_eq!(
                result.structured_content,
                Some(serde_json::to_value(&expected).expect("closed outcome value"))
            );
        }

        shutdown_test_pair(client, server_handle).await;
    }
}
