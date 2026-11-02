pub mod wire {
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
    pub use capture::wire::*;
}

#[path = "capture_protocol/configuration.rs"]
pub mod configuration;

use std::io::{self, Read};

pub const MAX_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Camera,
    Synthetic,
    Replay,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Synthetic => "Synthetic demo",
            Self::Replay => "Replay",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub model: String,
    pub serial: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceStatus {
    Connected(DeviceIdentity),
    Disconnected(DeviceIdentity),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcquisitionDiagnostics {
    pub sensor_clock_us: Option<u64>,
    pub total_events: Option<u64>,
    pub positive_events: Option<u64>,
    pub negative_events: Option<u64>,
    pub total_rate_hz: Option<f64>,
    pub positive_rate_hz: Option<f64>,
    pub negative_rate_hz: Option<f64>,
    pub backlog: Option<u32>,
    pub dropped_packets: Option<u64>,
    pub dropped_packets_available: bool,
    pub delivery_latency_ms: Option<f64>,
    pub driver_status_available: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingDiagnostics {
    pub phase: Option<wire::RecordingPhase>,
    pub path: Option<String>,
    pub bytes_written: Option<u64>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewDiagnostics {
    pub sequence: Option<u64>,
    pub fps: Option<f64>,
    pub accumulation_ms: Option<u32>,
    pub paused: bool,
    pub skipped_batches: Option<u64>,
    pub processing_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationDiagnostics {
    pub phase: Option<wire::VisualizationPhase>,
    pub sampled_events: Option<u64>,
    pub skipped_batches: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostics {
    pub acquisition: AcquisitionDiagnostics,
    pub recording: RecordingDiagnostics,
    pub preview: PreviewDiagnostics,
    pub visualization: VisualizationDiagnostics,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameData {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Devices(Vec<DeviceStatus>),
    Ready {
        source: Source,
        device: Option<DeviceIdentity>,
        sensor_clock_us: u64,
    },
    Diagnostics(Diagnostics),
    Frame(FrameData),
    Error {
        category: String,
        message: String,
    },
    Finished {
        total_events: u64,
        elapsed_seconds: f64,
        error: Option<String>,
    },
    DeviceCapabilities(configuration::Evk4DeviceCapabilities),
    ConfigurationState(configuration::ConfigurationState),
    ReplayAnalysisReady(crate::replay_analysis_ui::ReplayAnalysisReady),
    ReplayAnalysisProgressEvent(crate::replay_analysis_ui::ReplayAnalysisProgressEvent),
    ReplayAnalysisResult(crate::replay_analysis_ui::ReplayAnalysisResult),
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    TruncatedPrefix,
    InvalidLength,
    TooLarge,
    LengthMismatch,
    InvalidFlatbuffer(String),
    UnsupportedVersion(u16),
    UnknownUnion,
    InvalidFrameDimensions,
    InvalidFramePixels,
    InvalidSequence { previous: u64, received: u64 },
    Configuration(String),
    ReplayAnalysis(String),
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ProtocolError {}

pub fn read_message<R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
) -> io::Result<Option<Result<Message, ProtocolError>>> {
    let mut prefix = [0u8; 4];
    let mut got = 0;
    while got < prefix.len() {
        match reader.read(&mut prefix[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Ok(Some(Err(ProtocolError::TruncatedPrefix))),
            count => got += count,
        }
    }
    let length = u32::from_le_bytes(prefix) as usize;
    if length < 8 {
        return Ok(Some(Err(ProtocolError::InvalidLength)));
    }
    if length > MAX_ENVELOPE_BYTES {
        return Ok(Some(Err(ProtocolError::TooLarge)));
    }
    let mut bytes = vec![0; length + prefix.len()];
    bytes[..prefix.len()].copy_from_slice(&prefix);
    if reader.read_exact(&mut bytes[prefix.len()..]).is_err() {
        return Ok(Some(Err(ProtocolError::LengthMismatch)));
    }
    Ok(Some(decode_size_prefixed(&bytes, last_sequence)))
}

pub fn decode_size_prefixed(
    bytes: &[u8],
    last_sequence: &mut u64,
) -> Result<Message, ProtocolError> {
    if bytes.len() < 12 {
        return Err(ProtocolError::InvalidLength);
    }
    if bytes.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
        return Err(ProtocolError::TooLarge);
    }
    let declared = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if declared != bytes.len() - 4 {
        return Err(ProtocolError::LengthMismatch);
    }
    if !flatbuffers::buffer_has_identifier(bytes, "PCAP", true) {
        return Err(ProtocolError::InvalidFlatbuffer(
            "file identifier is not PCAP".into(),
        ));
    }
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(
        &flatbuffers::VerifierOptions::default(),
        bytes,
    )
    .map_err(|error| ProtocolError::InvalidFlatbuffer(error.to_string()))?;
    if envelope.version() != 1 {
        return Err(ProtocolError::UnsupportedVersion(envelope.version()));
    }
    let message = match envelope.payload_type() {
        wire::Payload::DeviceList => {
            let list = envelope
                .payload_as_device_list()
                .ok_or(ProtocolError::UnknownUnion)?;
            let devices = list
                .devices()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let identity = DeviceIdentity {
                                model: item.name().unwrap_or("Unknown model").to_owned(),
                                serial: item.serial().unwrap_or("Unknown serial").to_owned(),
                            };
                            match item.error() {
                                Some(error) if !error.is_empty() => {
                                    DeviceStatus::Disconnected(identity)
                                }
                                _ => DeviceStatus::Connected(identity),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Message::Devices(devices)
        }
        wire::Payload::SessionReady => {
            let ready = envelope
                .payload_as_session_ready()
                .ok_or(ProtocolError::UnknownUnion)?;
            let source = match ready.source() {
                wire::Source::Camera => Source::Camera,
                wire::Source::Synthetic => Source::Synthetic,
                wire::Source::Replay => Source::Replay,
                _ => return Err(ProtocolError::UnknownUnion),
            };
            let device = ready.device().map(|item| DeviceIdentity {
                model: item.name().unwrap_or("Unknown model").to_owned(),
                serial: item.serial().unwrap_or("Unknown serial").to_owned(),
            });
            Message::Ready {
                source,
                device,
                sensor_clock_us: ready.sensor_clock_us(),
            }
        }
        wire::Payload::Diagnostics => {
            let item = envelope
                .payload_as_diagnostics()
                .ok_or(ProtocolError::UnknownUnion)?;
            let a = item.acquisition();
            let driver_health = a.filter(|value| value.driver_status_available());
            let r = item.recording();
            let p = item.preview();
            let v = item.visualization();
            Message::Diagnostics(Diagnostics {
                acquisition: AcquisitionDiagnostics {
                    sensor_clock_us: a.map(|x| x.sensor_clock_us()),
                    total_events: a.map(|x| x.total_events()),
                    positive_events: a.map(|x| x.positive_events()),
                    negative_events: a.map(|x| x.negative_events()),
                    total_rate_hz: a.map(|x| x.total_rate_hz()),
                    positive_rate_hz: a.map(|x| x.positive_rate_hz()),
                    negative_rate_hz: a.map(|x| x.negative_rate_hz()),
                    backlog: driver_health
                        .filter(|x| x.driver_status_available())
                        .map(|x| x.backlog()),
                    dropped_packets: a
                        .filter(|x| x.dropped_packets_available())
                        .map(|x| x.dropped_packets()),
                    dropped_packets_available: a.is_some_and(|x| x.dropped_packets_available()),
                    delivery_latency_ms: driver_health
                        .filter(|x| x.driver_status_available())
                        .map(|x| x.delivery_latency_ms()),
                    driver_status_available: driver_health
                        .is_some_and(|x| x.driver_status_available()),
                },
                recording: RecordingDiagnostics {
                    phase: r.map(|x| x.phase()),
                    path: r.and_then(|x| x.path().map(str::to_owned)),
                    bytes_written: r.map(|x| x.bytes_written()),
                    events_written: r.map(|x| x.events_written()),
                    triggers_written: r.map(|x| x.triggers_written()),
                    queue_bytes: r.map(|x| x.queue_bytes()),
                    finalized: r.is_some_and(|x| x.finalized()),
                    error: r.and_then(|x| x.error().map(str::to_owned)),
                },
                preview: PreviewDiagnostics {
                    sequence: p.map(|x| x.sequence()),
                    fps: p.map(|x| x.fps()),
                    accumulation_ms: p.map(|x| x.accumulation_ms()),
                    paused: p.is_some_and(|x| x.paused()),
                    skipped_batches: p.map(|x| x.skipped_batches()),
                    processing_ms: p.map(|x| x.processing_ms()),
                },
                visualization: VisualizationDiagnostics {
                    phase: v.map(|x| x.phase()),
                    sampled_events: v.map(|x| x.sampled_events()),
                    skipped_batches: v.map(|x| x.skipped_batches()),
                    queue_bytes: v.map(|x| x.queue_bytes()),
                    error: v.and_then(|x| x.error().map(str::to_owned)),
                },
            })
        }
        wire::Payload::Frame => {
            let frame = envelope
                .payload_as_frame()
                .ok_or(ProtocolError::UnknownUnion)?;
            let count = (frame.width() as usize)
                .checked_mul(frame.height() as usize)
                .ok_or(ProtocolError::InvalidFrameDimensions)?;
            let pixels = frame.pixels().ok_or(ProtocolError::InvalidFramePixels)?;
            if frame.width() == 0
                || frame.height() == 0
                || frame.width() > 640
                || frame.height() > 640
                || frame.sensor_width() == 0
                || frame.sensor_height() == 0
                || count != pixels.len()
                || frame.width() > frame.sensor_width()
                || frame.height() > frame.sensor_height()
            {
                return Err(ProtocolError::InvalidFrameDimensions);
            }
            if pixels.bytes().iter().any(|pixel| *pixel > 2) {
                return Err(ProtocolError::InvalidFramePixels);
            }
            if frame.sequence() <= *last_sequence {
                return Err(ProtocolError::InvalidSequence {
                    previous: *last_sequence,
                    received: frame.sequence(),
                });
            }
            *last_sequence = frame.sequence();
            Message::Frame(FrameData {
                sequence: frame.sequence(),
                width: frame.width(),
                height: frame.height(),
                sensor_width: frame.sensor_width(),
                sensor_height: frame.sensor_height(),
                sensor_clock_us: frame.sensor_clock_us(),
                pixels: pixels.bytes().to_vec(),
            })
        }
        wire::Payload::SessionError => {
            let error = envelope
                .payload_as_session_error()
                .ok_or(ProtocolError::UnknownUnion)?;
            Message::Error {
                category: error.category().unwrap_or("Unknown error").to_owned(),
                message: error.message().unwrap_or("No details supplied").to_owned(),
            }
        }
        wire::Payload::SessionFinished => {
            let done = envelope
                .payload_as_session_finished()
                .ok_or(ProtocolError::UnknownUnion)?;
            Message::Finished {
                total_events: done.total_events(),
                elapsed_seconds: done.elapsed_seconds(),
                error: done.error().filter(|v| !v.is_empty()).map(str::to_owned),
            }
        }
        wire::Payload::DeviceCapabilities => Message::DeviceCapabilities(
            configuration::decode_device_capabilities(bytes)
                .map_err(|error| ProtocolError::Configuration(format!("{error:?}")))?,
        ),
        wire::Payload::ConfigurationState => Message::ConfigurationState(
            configuration::decode_configuration_state(bytes, None, None, None)
                .map_err(|error| ProtocolError::Configuration(format!("{error:?}")))?,
        ),
        wire::Payload::ReplayAnalysisReady => Message::ReplayAnalysisReady(
            crate::replay_analysis_wire::decode_ready(bytes)
                .map_err(ProtocolError::ReplayAnalysis)?,
        ),
        wire::Payload::ReplayAnalysisProgressEvent => Message::ReplayAnalysisProgressEvent(
            crate::replay_analysis_wire::decode_progress(bytes)
                .map_err(ProtocolError::ReplayAnalysis)?,
        ),
        wire::Payload::ReplayAnalysisResult => Message::ReplayAnalysisResult(
            crate::replay_analysis_wire::decode_result(bytes)
                .map_err(ProtocolError::ReplayAnalysis)?,
        ),
        wire::Payload::Command => Message::Command,
        _ => return Err(ProtocolError::UnknownUnion),
    };
    Ok(message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiCommand {
    StartRecording,
    StopRecording,
    PausePreview,
    ResumePreview,
    Shutdown,
    EnableRerun,
    DisableRerun,
}

impl UiCommand {
    pub fn wire_kind(self) -> wire::CommandKind {
        match self {
            Self::StartRecording => wire::CommandKind::StartRecording,
            Self::StopRecording => wire::CommandKind::StopRecording,
            Self::PausePreview => wire::CommandKind::PausePreview,
            Self::ResumePreview => wire::CommandKind::ResumePreview,
            Self::Shutdown => wire::CommandKind::Shutdown,
            Self::EnableRerun => wire::CommandKind::EnableRerun,
            Self::DisableRerun => wire::CommandKind::DisableRerun,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::StartRecording => "Start recording",
            Self::StopRecording => "Stop recording",
            Self::PausePreview => "Pause preview",
            Self::ResumePreview => "Resume preview",
            Self::Shutdown => "Shutdown",
            Self::EnableRerun => "Open in Rerun",
            Self::DisableRerun => "Disconnect Rerun",
        }
    }
}

pub fn encode_command(kind: UiCommand, path: &str, accumulation_ms: u32) -> Vec<u8> {
    use flatbuffers::FlatBufferBuilder;
    let mut builder = FlatBufferBuilder::new();
    let path = if path.is_empty() {
        None
    } else {
        Some(builder.create_string(path))
    };
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: kind.wire_kind(),
            path,
            accumulation_ms,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Command,
            payload: Some(command.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_fixture(sequence: u64, pixels: &[u8]) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let pixels = builder.create_vector(pixels);
        let frame = wire::Frame::create(
            &mut builder,
            &wire::FrameArgs {
                sequence,
                width: 2,
                height: 1,
                sensor_width: 2,
                sensor_height: 1,
                sensor_clock_us: 77,
                pixels: Some(pixels),
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version: 1,
                payload_type: wire::Payload::Frame,
                payload: Some(frame.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    #[test]
    fn command_labels_and_flatbuffer_envelopes_are_stable() {
        let expected = [
            (UiCommand::StartRecording, "Start recording"),
            (UiCommand::StopRecording, "Stop recording"),
            (UiCommand::PausePreview, "Pause preview"),
            (UiCommand::ResumePreview, "Resume preview"),
            (UiCommand::Shutdown, "Shutdown"),
            (UiCommand::EnableRerun, "Open in Rerun"),
            (UiCommand::DisableRerun, "Disconnect Rerun"),
        ];
        for (command, label) in expected {
            assert_eq!(command.label(), label);
            let bytes = encode_command(command, "/tmp/run.mcap", 50);
            assert_eq!(
                u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
                bytes.len() - 4
            );
            assert!(flatbuffers::buffer_has_identifier(&bytes, "PCAP", true));
        }
    }

    #[test]
    fn truncated_direct_envelopes_are_rejected_without_consuming_sequence() {
        for length in 0..12 {
            let mut bytes = vec![0; length];
            if length >= 4 {
                bytes[..4].copy_from_slice(&((length - 4) as u32).to_le_bytes());
            }
            let mut sequence = 19;
            assert!(matches!(
                decode_size_prefixed(&bytes, &mut sequence),
                Err(ProtocolError::InvalidLength)
            ));
            assert_eq!(sequence, 19);
        }
    }

    #[test]
    fn unavailable_driver_health_remains_unknown_after_decoding() {
        for (present, driver_status_available, dropped_available, backlog) in [
            (false, false, false, 0),
            (true, false, false, 0),
            (true, false, false, 7),
            (true, false, true, 7),
            (true, true, false, 7),
            (true, true, true, 7),
        ] {
            let mut builder = flatbuffers::FlatBufferBuilder::new();
            let acquisition = present.then(|| {
                wire::AcquisitionDiagnostics::create(
                    &mut builder,
                    &wire::AcquisitionDiagnosticsArgs {
                        total_events: 41,
                        backlog,
                        dropped_packets: 9,
                        dropped_packets_available: dropped_available,
                        delivery_latency_ms: 13.5,
                        driver_status_available,
                        ..Default::default()
                    },
                )
            });
            let diagnostics = wire::Diagnostics::create(
                &mut builder,
                &wire::DiagnosticsArgs {
                    acquisition,
                    ..Default::default()
                },
            );
            let envelope = wire::Envelope::create(
                &mut builder,
                &wire::EnvelopeArgs {
                    version: 1,
                    payload_type: wire::Payload::Diagnostics,
                    payload: Some(diagnostics.as_union_value()),
                },
            );
            builder.finish_size_prefixed(envelope, Some("PCAP"));
            let Message::Diagnostics(decoded) =
                decode_size_prefixed(builder.finished_data(), &mut 0).unwrap()
            else {
                panic!("diagnostics payload expected");
            };
            assert_eq!(decoded.acquisition.total_events, present.then_some(41));
            assert_eq!(
                decoded.acquisition.driver_status_available,
                driver_status_available
            );
            assert_eq!(
                decoded.acquisition.backlog,
                driver_status_available.then_some(backlog)
            );
            assert_eq!(
                decoded.acquisition.dropped_packets,
                dropped_available.then_some(9)
            );
            assert_eq!(
                decoded.acquisition.dropped_packets_available,
                dropped_available
            );
            assert_eq!(
                decoded.acquisition.delivery_latency_ms,
                driver_status_available.then_some(13.5)
            );
        }
    }

    #[test]
    fn unavailable_drop_count_does_not_hide_measured_backlog_or_latency() {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let acquisition = wire::AcquisitionDiagnostics::create(
            &mut builder,
            &wire::AcquisitionDiagnosticsArgs {
                backlog: 7,
                dropped_packets: 0,
                dropped_packets_available: false,
                delivery_latency_ms: 13.5,
                driver_status_available: true,
                ..Default::default()
            },
        );
        let diagnostics = wire::Diagnostics::create(
            &mut builder,
            &wire::DiagnosticsArgs {
                acquisition: Some(acquisition),
                ..Default::default()
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version: 1,
                payload_type: wire::Payload::Diagnostics,
                payload: Some(diagnostics.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        let Message::Diagnostics(decoded) =
            decode_size_prefixed(builder.finished_data(), &mut 0).unwrap()
        else {
            panic!("diagnostics payload expected");
        };

        assert!(decoded.acquisition.driver_status_available);
        assert_eq!(decoded.acquisition.backlog, Some(7));
        assert_eq!(decoded.acquisition.dropped_packets, None);
        assert_eq!(decoded.acquisition.delivery_latency_ms, Some(13.5));
    }

    #[test]
    fn binary_frame_validates_dimensions_pixels_and_monotonic_sequence() {
        let mut sequence = 0;
        let decoded = decode_size_prefixed(&frame_fixture(1, &[1, 2]), &mut sequence).unwrap();
        let Message::Frame(frame) = decoded else {
            panic!("frame payload expected")
        };
        assert_eq!((frame.sequence, frame.width, frame.height), (1, 2, 1));
        assert_eq!(frame.pixels, vec![1, 2]);
        assert!(matches!(
            decode_size_prefixed(&frame_fixture(1, &[1, 2]), &mut sequence),
            Err(ProtocolError::InvalidSequence { .. })
        ));
        assert!(matches!(
            decode_size_prefixed(&frame_fixture(2, &[1, 3]), &mut sequence),
            Err(ProtocolError::InvalidFramePixels)
        ));
    }

    #[test]
    fn stream_reader_preserves_size_prefix_and_reads_consecutive_frames() {
        let mut encoded = frame_fixture(1, &[1, 2]);
        encoded.extend(frame_fixture(2, &[2, 1]));
        let mut reader = std::io::Cursor::new(encoded);
        let mut sequence = 0;
        for expected in 1..=2 {
            let message = read_message(&mut reader, &mut sequence)
                .unwrap()
                .unwrap()
                .unwrap();
            let Message::Frame(frame) = message else {
                panic!("frame payload expected")
            };
            assert_eq!(frame.sequence, expected);
        }
        assert!(read_message(&mut reader, &mut sequence).unwrap().is_none());
    }

    #[test]
    fn stream_reader_rejects_truncated_prefix_and_payload() {
        let mut sequence = 0;
        let mut prefix = std::io::Cursor::new(vec![1, 2]);
        assert!(matches!(
            read_message(&mut prefix, &mut sequence).unwrap(),
            Some(Err(ProtocolError::TruncatedPrefix))
        ));
        let mut encoded = frame_fixture(1, &[1, 2]);
        encoded.pop();
        let mut truncated = std::io::Cursor::new(encoded);
        assert!(matches!(
            read_message(&mut truncated, &mut sequence).unwrap(),
            Some(Err(ProtocolError::LengthMismatch))
        ));
    }

    #[test]
    fn rejects_wrong_identifier_truncated_and_mismatched_envelopes() {
        let mut sequence = 0;
        let fixture = frame_fixture(1, &[1, 2]);
        assert!(matches!(
            decode_size_prefixed(&fixture[..6], &mut sequence),
            Err(ProtocolError::InvalidLength)
        ));
        let mut wrong_id = fixture.clone();
        wrong_id[8..12].copy_from_slice(b"NOPE");
        assert!(matches!(
            decode_size_prefixed(&wrong_id, &mut sequence),
            Err(ProtocolError::InvalidFlatbuffer(_))
        ));
        let mut wrong_length = fixture;
        wrong_length[0] = wrong_length[0].wrapping_add(1);
        assert!(matches!(
            decode_size_prefixed(&wrong_length, &mut sequence),
            Err(ProtocolError::LengthMismatch)
        ));
    }

    fn initial_configuration(generation: u64) -> configuration::ConfigurationState {
        configuration::ConfigurationState {
            session_generation: generation,
            request_id: 1,
            requested: configuration::DeviceSensorConfiguration::default(),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::NotRequested,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState {
                session_generation: generation,
                ..Default::default()
            },
            error: None,
        }
    }

    #[test]
    fn payload_eight_and_nine_use_typed_production_codecs() {
        let capabilities = configuration::evk4_device_capabilities("0.18.2", None).unwrap();
        let capability_packet = configuration::encode_device_capabilities(&capabilities).unwrap();
        let mut sequence = 0;
        let Message::DeviceCapabilities(decoded_capabilities) =
            decode_size_prefixed(&capability_packet, &mut sequence).unwrap()
        else {
            panic!("device capabilities payload expected")
        };
        assert_eq!(decoded_capabilities, capabilities);
        assert!(
            decoded_capabilities.attributes[..13]
                .iter()
                .all(|attribute| {
                    attribute.bounds.knowledge == wire::ConstraintKnowledge::Unknown
                })
        );

        let state = initial_configuration(42);
        let state_packet = configuration::encode_configuration_state(&state).unwrap();
        let Message::ConfigurationState(decoded_state) =
            decode_size_prefixed(&state_packet, &mut sequence).unwrap()
        else {
            panic!("configuration state payload expected")
        };
        assert_eq!(decoded_state, state);
        assert_eq!(decoded_state.session_generation, 42);
        assert_eq!(decoded_state.request_id, 1);
        assert_eq!(decoded_state.apply_status, wire::ApplyStatus::NotRequested);
        assert_eq!(decoded_state.readback_mode, wire::ReadbackMode::Unavailable);
        assert_eq!(decoded_state.acknowledged_request_id, 0);
    }

    #[test]
    fn canonical_codec_rejects_an_acknowledgement_older_than_its_request() {
        let mut state = initial_configuration(42);
        state.request_id = 2;
        state.apply_status = wire::ApplyStatus::AppliedUnverified;
        state.applied = Some(state.requested.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.acknowledged_request_id = 1;
        assert!(matches!(
            configuration::encode_configuration_state(&state),
            Err(configuration::ConfigurationError::InvalidAcknowledgement)
        ));
    }

    #[test]
    fn canonical_capability_codec_rejects_unsupported_mutability() {
        let mut capabilities = configuration::evk4_device_capabilities("0.18.2", None).unwrap();
        capabilities.attributes[29].writable = true;
        assert!(configuration::encode_device_capabilities(&capabilities).is_err());
    }
}
