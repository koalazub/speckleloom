#[cfg_attr(not(test), allow(unused_imports))]
pub use capture_protocol_core::{
    AcquisitionDiagnostics, CommonMessage, DerivedMcapDiagnostics, DeviceIdentity, DeviceStatus,
    Diagnostics, DisplayAdjustmentDiagnostics, FrameData, HotPixelBaselineReport,
    HotPixelCandidateReport, HotPixelProfileState, MAX_ENVELOPE_BYTES, PiezoDiagnostics,
    PreviewDiagnostics, ProtocolError, RawEvidenceDiagnostics, RecordingDiagnostics,
    RepresentativeEventWindowBucketDiagnostics, RepresentativeEventWindowDiagnostics, Source,
    VisualizationDiagnostics, configuration, encode_command, encode_hot_pixel_baseline_command,
    recording_context, wire,
};

pub use capture_protocol_core::CommandKind as UiCommand;

use std::io::{self, Read};

#[path = "capture_protocol/replay_wire.rs"]
pub(crate) mod replay_wire;

#[cfg(test)]
#[path = "capture_protocol/configuration_tests.rs"]
mod configuration_tests;

#[cfg(test)]
#[path = "capture_protocol/display_adjustment_tests.rs"]
mod display_adjustment_tests;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Devices(Vec<DeviceStatus>),
    Ready {
        source: Source,
        device: Option<DeviceIdentity>,
        sensor_clock_us: u64,
    },
    Diagnostics(Box<Diagnostics>),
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
    ConfigurationState(Box<configuration::ConfigurationState>),
    ReplayAnalysisReady(crate::replay_analysis_ui::ReplayAnalysisReady),
    ReplayAnalysisProgressEvent(crate::replay_analysis_ui::ReplayAnalysisProgressEvent),
    ReplayAnalysisResult(crate::replay_analysis_ui::ReplayAnalysisResult),
    HotPixelBaselineReport(HotPixelBaselineReport),
    Command,
    Piezo(Box<native_stream_types::PiezoBatch>),
}

impl From<CommonMessage> for Message {
    fn from(message: CommonMessage) -> Self {
        match message {
            CommonMessage::Devices(devices) => Self::Devices(devices),
            CommonMessage::Ready {
                source,
                device,
                sensor_clock_us,
            } => Self::Ready {
                source,
                device: device.map(|device| DeviceIdentity {
                    model: device.name,
                    serial: device.serial,
                }),
                sensor_clock_us,
            },
            CommonMessage::Diagnostics(diagnostics) => Self::Diagnostics(diagnostics),
            CommonMessage::Frame(frame) => Self::Frame(frame),
            CommonMessage::Error { category, message } => Self::Error { category, message },
            CommonMessage::Finished {
                total_events,
                elapsed_seconds,
                error,
            } => Self::Finished {
                total_events,
                elapsed_seconds,
                error,
            },
            CommonMessage::DeviceCapabilities(capabilities) => {
                Self::DeviceCapabilities(capabilities)
            }
            CommonMessage::ConfigurationState(state) => Self::ConfigurationState(state),
            CommonMessage::Command(_) => Self::Command,
            CommonMessage::Piezo(batch) => Self::Piezo(batch),
        }
    }
}

struct PrefixCapturingReader<'a, R> {
    inner: &'a mut R,
    prefix: [u8; std::mem::size_of::<u32>()],
    captured: usize,
    truncated_prefix: bool,
}

impl<R: Read> Read for PrefixCapturingReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        if self.captured < self.prefix.len() {
            if count == 0 && self.captured > 0 {
                self.truncated_prefix = true;
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "capture protocol truncated prefix",
                ));
            }
            let available = count.min(self.prefix.len() - self.captured);
            self.prefix[self.captured..self.captured + available]
                .copy_from_slice(&buffer[..available]);
            self.captured += available;
        }
        Ok(count)
    }
}

pub fn read_message<R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
) -> io::Result<Option<Result<Message, ProtocolError>>> {
    let mut recording = PrefixCapturingReader {
        inner: reader,
        prefix: [0_u8; std::mem::size_of::<u32>()],
        captured: 0,
        truncated_prefix: false,
    };
    match capture_protocol_core::read_packet(&mut recording) {
        Ok(None) => Ok(None),
        Ok(Some(packet)) => Ok(Some(decode_size_prefixed(&packet, last_sequence))),
        Err(error) => {
            if recording.truncated_prefix {
                return Ok(Some(Err(ProtocolError::TruncatedPrefix)));
            }
            if recording.captured < recording.prefix.len() {
                return Err(error);
            }
            let length = u32::from_le_bytes(recording.prefix) as usize;
            if length < 8 {
                return Ok(Some(Err(ProtocolError::InvalidLength)));
            }
            if length > MAX_ENVELOPE_BYTES {
                return Ok(Some(Err(ProtocolError::TooLarge)));
            }
            Ok(Some(Err(ProtocolError::LengthMismatch)))
        }
    }
}

pub fn decode_size_prefixed(
    bytes: &[u8],
    last_sequence: &mut u64,
) -> Result<Message, ProtocolError> {
    let envelope = capture_protocol_core::decode_envelope(bytes)?;
    if envelope.payload_type() == wire::Payload::HotPixelBaselineReport {
        return capture_protocol_core::decode_hot_pixel_baseline_report(bytes)
            .map(Message::HotPixelBaselineReport);
    }
    capture_protocol_core::decode_message_ext(&envelope, bytes, last_sequence, decode_extension)
}

fn decode_extension(
    payload_type: wire::Payload,
    envelope: &wire::Envelope<'_>,
) -> Result<Message, ProtocolError> {
    match payload_type {
        wire::Payload::ReplayAnalysisReady => replay_wire::wrap_extension(
            payload_type,
            crate::replay_analysis_wire::decode_ready_envelope(envelope),
        )
        .map(Message::ReplayAnalysisReady),
        wire::Payload::ReplayAnalysisProgressEvent => replay_wire::wrap_extension(
            payload_type,
            crate::replay_analysis_wire::decode_progress_envelope(envelope),
        )
        .map(Message::ReplayAnalysisProgressEvent),
        wire::Payload::ReplayAnalysisResult => replay_wire::wrap_extension(
            payload_type,
            crate::replay_analysis_wire::decode_result_envelope(envelope),
        )
        .map(Message::ReplayAnalysisResult),
        other => Err(ProtocolError::UnsupportedPayload(other)),
    }
}

#[cfg(test)]
mod hot_pixel_protocol_tests {
    use super::*;
    use std::io::{self, Cursor, Read};

    fn report() -> HotPixelBaselineReport {
        let mut pixel_mask = vec![0_u64; native_stream_types::EVK4_PIXEL_MASK_PROFILE.word_count];
        native_stream_types::EVK4_PIXEL_MASK_PROFILE
            .place_pixel(&mut pixel_mask, 0, 1167, 601)
            .unwrap();
        HotPixelBaselineReport {
            status: wire::HotPixelBaselineStatus::Completed,
            generation: 41,
            sensor_width: 1280,
            sensor_height: 720,
            start_sensor_time_us: 10,
            end_sensor_time_us: 10_000_010,
            window_duration_us: 10_000_000,
            sampled_event_count: 1_000_000,
            median_rate_hz: 2.5,
            threshold_rate_hz: 250.0,
            candidate_count: 1,
            overflow_count: 0,
            candidates: vec![HotPixelCandidateReport {
                x: 1167,
                y: 601,
                event_count: 900_000,
                rate_hz: 90_000.0,
            }],
            profile: HotPixelProfileState::Active(native_stream_types::EVK4_HOT_PIXEL_PROFILE),
            pixel_mask,
        }
    }

    #[test]
    fn hot_pixel_baseline_report_decodes_through_the_backend_decoder() {
        let bytes = capture_protocol_core::encode_hot_pixel_baseline_report(&report()).unwrap();
        let mut sequence = 17;
        let Message::HotPixelBaselineReport(decoded) =
            decode_size_prefixed(&bytes, &mut sequence).unwrap()
        else {
            panic!("expected a hot-pixel baseline report");
        };
        assert_eq!(decoded, report());
        assert_eq!(sequence, 17);

        let mut reader = Cursor::new(bytes);
        let Message::HotPixelBaselineReport(streamed) = read_message(&mut reader, &mut sequence)
            .unwrap()
            .unwrap()
            .unwrap()
        else {
            panic!("expected a hot-pixel baseline report");
        };
        assert_eq!(streamed, report());
        assert!(read_message(&mut reader, &mut sequence).unwrap().is_none());
        assert_eq!(sequence, 17);
    }

    #[test]
    fn hot_pixel_command_encoder_rejects_zero_generation_and_other_kinds() {
        assert_eq!(
            capture_protocol_core::encode_hot_pixel_baseline_command(
                UiCommand::StartHotPixelBaseline,
                0
            ),
            Err(ProtocolError::InvalidHotPixelCommand)
        );
        assert_eq!(
            capture_protocol_core::encode_hot_pixel_baseline_command(UiCommand::PausePreview, 9),
            Err(ProtocolError::InvalidHotPixelCommand)
        );
        let bytes = capture_protocol_core::encode_hot_pixel_baseline_command(
            UiCommand::StopHotPixelBaseline,
            9,
        )
        .unwrap();
        let envelope = capture_protocol_core::decode_envelope(&bytes).unwrap();
        let command = capture_protocol_core::decode_command(
            envelope.payload_as_command().expect("command payload"),
        )
        .unwrap();
        assert_eq!(command.kind, wire::CommandKind::StopHotPixelBaseline);
        assert_eq!(command.baseline_generation, 9);
    }

    #[test]
    fn malformed_hot_pixel_reports_and_framing_stay_typed_errors() {
        let mut invalid = report();
        invalid.candidate_count = 2;
        assert_eq!(
            capture_protocol_core::encode_hot_pixel_baseline_report(&invalid),
            Err(ProtocolError::InvalidHotPixelReport)
        );

        let mut prefix = (MAX_ENVELOPE_BYTES as u32 + 1).to_le_bytes().to_vec();
        assert_eq!(
            read_message(&mut prefix.as_slice(), &mut 0).unwrap(),
            Some(Err(ProtocolError::TooLarge))
        );
        prefix.truncate(3);
        assert_eq!(
            read_message(&mut prefix.as_slice(), &mut 0).unwrap(),
            Some(Err(ProtocolError::TruncatedPrefix))
        );
    }

    #[test]
    fn framing_preserves_invalid_length_and_short_payload_errors() {
        let short_length = 7_u32.to_le_bytes();
        assert_eq!(
            read_message(&mut short_length.as_slice(), &mut 0).unwrap(),
            Some(Err(ProtocolError::InvalidLength))
        );
        let mut packet = capture_protocol_core::encode_command(UiCommand::Shutdown, "", 0);
        packet.pop();
        assert_eq!(
            read_message(&mut packet.as_slice(), &mut 0).unwrap(),
            Some(Err(ProtocolError::LengthMismatch))
        );
    }

    #[test]
    fn framing_propagates_source_errors() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "fixture source failed",
                ))
            }
        }
        assert!(read_message(&mut FailingReader, &mut 0).is_err());
    }
}
