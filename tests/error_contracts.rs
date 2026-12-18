mod support;

#[path = "../src/replay_clip.rs"]
#[allow(dead_code)]
mod replay_clip;

mod protocol {
    pub use native_replay::replay_protocol::*;
}

use std::{error::Error, io, path::PathBuf};

use capture_protocol_core::{
    MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES, ProtocolError, declared_packet_length,
    decode_envelope, wire::CommandKind,
};
use event_filters::{
    FilterError, FilterKind, FilterSpec, MAX_FILTER_COUNT, PlaybackRateError, PlaybackSelection,
    PlaybackSelectionError, validate_filter_identity, validate_playback_rate,
};
use native_camera::{CameraOpenError, CameraOpenErrorKind, NativeConfigurationValidationError};
use native_preview::{MetalError, NativePreview, PreviewError};
use native_raw_evt3::{RawEvt3Error, RecoveryIssue};
use native_replay::{
    NativeReplayError, NativeReplayReader, ReplayOptions,
    replay_index_codec::REPLAY_INDEX_HEADER_BYTES,
    replay_protocol::{self, DiagnosticCategory},
};
use prophesee_events::{
    raw_evt3::{DerivationError, RawEvt3ReadError, RawEvt3Recording, source_sha256_hex},
    replay_index::{ReplayIndexError, build_replay_index, inspect_replay_index},
};
use support::{TestResult, contracts, expect_error, with_context};

fn source<'a>(error: &'a (dyn Error + 'static)) -> TestResult<&'a (dyn Error + 'static)> {
    let source = error
        .source()
        .ok_or_else(|| format!("error must expose a source: {error}"))?;
    Ok(source)
}

fn io_source<'a>(error: &'a (dyn Error + 'static)) -> TestResult<&'a io::Error> {
    let source = source(error)?;
    let io_error = source
        .downcast_ref::<io::Error>()
        .ok_or_else(|| format!("error source must be io::Error: {error}"))?;
    Ok(io_error)
}

fn assert_invalid_replay_option(
    error: &NativeReplayError,
    expected_detail: &str,
) -> TestResult<()> {
    match error {
        NativeReplayError::InvalidOption(detail) => {
            assert_eq!(detail.as_str(), expected_detail);
            assert_eq!(
                error.to_string(),
                format!(
                    "{} {expected_detail}",
                    contracts::INVALID_REPLAY_OPTION_PREFIX
                )
            );
            assert!(
                Error::source(error).is_none(),
                "invalid replay option must not expose a source: {error:?}"
            );
            Ok(())
        }
        other => Err(format!("expected NativeReplayError::InvalidOption, got {other:?}").into()),
    }
}

#[test]
fn typed_library_errors_preserve_thiserror_source_chains() -> TestResult<()> {
    let configuration = NativeConfigurationValidationError::RateLimiterPeriod;
    let camera = CameraOpenError::Configuration(configuration.clone());
    assert_eq!(camera.kind(), CameraOpenErrorKind::OpenFailure);
    assert_eq!(camera.category(), "camera_open");
    assert_eq!(
        camera.to_string(),
        "application rate-limiter period must be 1..=200 microseconds"
    );
    let camera_source = source(&camera)?;
    assert_eq!(
        camera_source.downcast_ref::<NativeConfigurationValidationError>(),
        Some(&configuration)
    );
    assert!(camera_source.downcast_ref::<io::Error>().is_none());
    assert!(Error::source(camera_source).is_none());

    let read = RawEvt3ReadError::OpenHash {
        source: io::Error::new(io::ErrorKind::PermissionDenied, "hash source leaf"),
    };
    assert_eq!(
        read.to_string(),
        "cannot open raw EVT3 container hash: hash source leaf"
    );
    let direct = io_source(&read)?;
    assert_eq!(direct.kind(), io::ErrorKind::PermissionDenied);
    let error = DerivationError::Source(read);
    assert_eq!(
        error.to_string(),
        "cannot open raw EVT3 container hash: hash source leaf"
    );
    let leaf = source(&error)?;
    assert_eq!(
        leaf.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::PermissionDenied)
    );

    let index = ReplayIndexError::OpenSource {
        source: io::Error::new(io::ErrorKind::NotFound, "replay index leaf"),
    };
    assert_eq!(
        index.to_string(),
        "cannot open MCAP source: replay index leaf"
    );
    let index_leaf = io_source(&index)?;
    assert_eq!(index_leaf.kind(), io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn camera_open_error_variants_map_kinds_categories_and_sources() -> TestResult<()> {
    let reader = CameraOpenError::ReaderSpawn {
        source: io::Error::new(io::ErrorKind::PermissionDenied, "reader spawn leaf"),
    };
    assert_eq!(reader.kind(), CameraOpenErrorKind::OpenFailure);
    assert_eq!(reader.category(), "camera_open");
    assert_eq!(
        reader.to_string(),
        "could not start the native camera reader: reader spawn leaf"
    );
    let reader_source = io_source(&reader)?;
    assert_eq!(reader_source.kind(), io::ErrorKind::PermissionDenied);

    let no_device = CameraOpenError::NoDevice { identity: None };
    assert_eq!(no_device.kind(), CameraOpenErrorKind::Unavailable);
    assert_eq!(no_device.category(), "camera_unavailable");
    assert_eq!(no_device.to_string(), "no supported camera was found");
    assert!(Error::source(&no_device).is_none());

    let multiple = CameraOpenError::MultipleDevices { count: 2 };
    assert_eq!(multiple.kind(), CameraOpenErrorKind::OpenFailure);
    assert_eq!(
        multiple.to_string(),
        "multiple cameras matched the requested identity: 2"
    );
    assert!(Error::source(&multiple).is_none());

    let width = CameraOpenError::UnsupportedWidth { width: 0 };
    assert_eq!(width.kind(), CameraOpenErrorKind::Unsupported);
    assert_eq!(width.category(), "camera_unsupported");
    assert_eq!(width.to_string(), "unsupported camera width 0");
    assert!(Error::source(&width).is_none());
    Ok(())
}

#[test]
fn raw_evt3_read_errors_preserve_typed_sources_and_messages() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let not_regular = expect_error(
        RawEvt3Recording::read(directory.path()),
        "directory must not be accepted as a raw EVT3 container",
    )?;
    assert!(
        matches!(&not_regular, RawEvt3ReadError::NotRegularFile),
        "unexpected raw read error: {not_regular:?}"
    );
    assert_eq!(
        not_regular.to_string(),
        "raw EVT3 container must be a regular file"
    );
    assert!(Error::source(&not_regular).is_none());

    let missing = directory.path().join("missing.raw");
    let inspect = expect_error(
        RawEvt3Recording::read(&missing),
        "missing raw EVT3 container must be rejected",
    )?;
    assert!(
        matches!(&inspect, RawEvt3ReadError::Inspect { .. }),
        "unexpected raw read error: {inspect:?}"
    );
    let inspect_source = io_source(&inspect)?;
    assert_eq!(inspect_source.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        inspect.to_string(),
        format!("cannot inspect raw EVT3 container: {inspect_source}")
    );

    let hash = expect_error(
        source_sha256_hex(&missing),
        "missing raw EVT3 container hash must be rejected",
    )?;
    assert!(
        matches!(&hash, RawEvt3ReadError::OpenHash { .. }),
        "unexpected raw hash error: {hash:?}"
    );
    let hash_source = io_source(&hash)?;
    assert_eq!(hash_source.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        hash.to_string(),
        format!("cannot open raw EVT3 container hash: {hash_source}")
    );

    let incomplete = RawEvt3ReadError::Incomplete {
        source: RecoveryIssue::MissingCompletion,
    };
    assert_eq!(
        incomplete.to_string(),
        "raw EVT3 container is incomplete and cannot be derived as a complete event MCAP: completion marker is absent"
    );
    let incomplete_source = source(&incomplete)?;
    assert_eq!(
        incomplete_source.downcast_ref::<RecoveryIssue>(),
        Some(&RecoveryIssue::MissingCompletion)
    );

    let invalid_container = RawEvt3ReadError::Read {
        source: RawEvt3Error::InvalidContainer("bad block".into()),
    };
    assert_eq!(
        invalid_container.to_string(),
        "cannot read raw EVT3 container: invalid raw EVT3 container: bad block"
    );
    let container_source = source(&invalid_container)?;
    assert!(matches!(
        container_source.downcast_ref::<RawEvt3Error>(),
        Some(RawEvt3Error::InvalidContainer(_))
    ));

    let derived = DerivationError::OutputExists {
        path: PathBuf::from("/tmp/existing-derived.mcap"),
    };
    assert_eq!(
        derived.to_string(),
        "derived MCAP destination already exists: /tmp/existing-derived.mcap"
    );
    assert!(Error::source(&derived).is_none());
    Ok(())
}

#[test]
fn replay_index_errors_preserve_sources_and_typed_bounds() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("missing.mcap");
    let output = directory.path().join("missing.pcapridx");
    let missing_error = expect_error(
        build_replay_index(&missing, &output),
        "missing replay index source must be rejected",
    )?;
    assert!(
        matches!(&missing_error, ReplayIndexError::InspectSource { .. }),
        "unexpected replay index error: {missing_error:?}"
    );
    let missing_source = io_source(&missing_error)?;
    assert_eq!(missing_source.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        missing_error.to_string(),
        format!("cannot inspect MCAP source: {missing_source}")
    );
    assert!(!output.exists());

    let truncated = expect_error(
        inspect_replay_index(&[]),
        "empty replay index must be rejected",
    )?;
    let truncated_is_expected = match &truncated {
        ReplayIndexError::TruncatedHeader { bytes, minimum } => {
            *bytes == 0 && *minimum == REPLAY_INDEX_HEADER_BYTES
        }
        _ => false,
    };
    assert!(
        truncated_is_expected,
        "unexpected replay index error: {truncated:?}"
    );
    assert_eq!(
        truncated.to_string(),
        format!(
            "replay index is too short for its {REPLAY_INDEX_HEADER_BYTES}-byte header (0 bytes)"
        )
    );
    assert!(Error::source(&truncated).is_none());

    let invalid_magic_bytes = vec![0_u8; REPLAY_INDEX_HEADER_BYTES];
    let invalid_magic = expect_error(
        inspect_replay_index(&invalid_magic_bytes),
        "invalid replay index magic must be rejected",
    )?;
    assert!(
        matches!(&invalid_magic, ReplayIndexError::InvalidMagic),
        "unexpected replay index error: {invalid_magic:?}"
    );
    assert_eq!(
        invalid_magic.to_string(),
        "replay index magic does not match PCAPRIDX"
    );
    assert!(Error::source(&invalid_magic).is_none());

    let destination = directory.path().join("cleanup.pcapridx");
    let primary = ReplayIndexError::WriteOutput {
        source: io::Error::new(io::ErrorKind::BrokenPipe, "primary index write"),
    };
    let cleanup = ReplayIndexError::CleanupOutput {
        destination: destination.clone(),
        source: io::Error::new(io::ErrorKind::PermissionDenied, "cleanup unlink"),
    };
    let cleanup_failed = ReplayIndexError::CleanupFailed {
        primary: Box::new(primary),
        cleanup: Box::new(cleanup),
    };
    assert_eq!(
        cleanup_failed.to_string(),
        format!(
            "cannot write replay index output: primary index write; cleanup failed: cannot remove incomplete replay index {}: cleanup unlink",
            destination.display()
        )
    );
    let primary_source = source(&cleanup_failed)?;
    let primary = primary_source
        .downcast_ref::<Box<ReplayIndexError>>()
        .ok_or_else(|| {
            format!("primary cleanup source must be boxed ReplayIndexError: {primary_source}")
        })?;
    assert!(matches!(
        primary.as_ref(),
        ReplayIndexError::WriteOutput { .. }
    ));
    let primary_leaf = io_source(primary_source)?;
    assert_eq!(primary_leaf.kind(), io::ErrorKind::BrokenPipe);
    Ok(())
}

#[test]
fn native_replay_errors_preserve_io_mcap_sources_and_validate_bounds() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("missing.mcap");
    let missing_error = expect_error(
        NativeReplayReader::open(&missing),
        "missing replay source must be rejected",
    )?;
    assert!(
        matches!(&missing_error, NativeReplayError::Io(_)),
        "unexpected replay error: {missing_error:?}"
    );
    let missing_source = io_source(&missing_error)?;
    assert_eq!(missing_source.kind(), io::ErrorKind::NotFound);
    assert_eq!(missing_error.to_string(), missing_source.to_string());

    let malformed_path = directory.path().join("malformed.mcap");
    std::fs::write(&malformed_path, b"not an mcap recording")?;
    let malformed_error = expect_error(
        NativeReplayReader::open(&malformed_path),
        "malformed MCAP must be rejected",
    )?;
    assert!(
        matches!(&malformed_error, NativeReplayError::Mcap(_)),
        "unexpected malformed replay error: {malformed_error:?}"
    );
    let malformed_source = source(&malformed_error)?;
    assert!(
        malformed_source.downcast_ref::<mcap::McapError>().is_some(),
        "malformed MCAP source must preserve mcap::McapError: {malformed_source}"
    );
    assert_eq!(
        malformed_error.to_string(),
        format!("MCAP error: {malformed_source}")
    );

    let zero_events = ReplayOptions {
        max_events_per_batch: 0,
        ..ReplayOptions::default()
    };
    let zero_events_error = expect_error(
        NativeReplayReader::open_with_options(&missing, zero_events),
        "zero event batch bound must be rejected before opening the source",
    )?;
    assert_invalid_replay_option(
        &zero_events_error,
        &format!(
            "max_events_per_batch must be between 1 and {}",
            native_stream_types::MAX_NATIVE_BATCH_EVENTS
        ),
    )?;

    let zero_span = ReplayOptions {
        max_batch_span_us: 0,
        ..ReplayOptions::default()
    };
    let zero_span_error = expect_error(
        NativeReplayReader::open_with_options(&missing, zero_span),
        "zero batch span must be rejected before opening the source",
    )?;
    assert_invalid_replay_option(&zero_span_error, "max_batch_span_us must be positive")?;

    let small_index = ReplayOptions {
        max_index_bytes: 1023,
        ..ReplayOptions::default()
    };
    let small_index_error = expect_error(
        NativeReplayReader::open_with_options(&missing, small_index),
        "undersized index bound must be rejected before opening the source",
    )?;
    assert_invalid_replay_option(&small_index_error, "max_index_bytes must be at least 1024")?;
    Ok(())
}

#[test]
fn event_filter_and_playback_bounds_report_typed_errors() -> TestResult<()> {
    let zero_refractory = expect_error(
        FilterSpec::PerPixelRefractory { refractory_us: 0 }.validate_encoding(),
        "zero refractory must be rejected",
    )?;
    assert_eq!(zero_refractory, FilterError::ZeroRefractory);
    assert_eq!(
        zero_refractory.to_string(),
        "refractory_us must be positive"
    );
    assert!(Error::source(&zero_refractory).is_none());

    let duplicate = expect_error(
        validate_filter_identity(&[
            FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            },
            FilterSpec::Polarity {
                include_on: false,
                include_off: true,
            },
        ]),
        "duplicate filter kinds must be rejected",
    )?;
    assert_eq!(
        duplicate,
        FilterError::DuplicateFilterKind(FilterKind::Polarity)
    );
    assert_eq!(
        duplicate.to_string(),
        "a filter type may appear only once in the pipeline"
    );
    assert!(Error::source(&duplicate).is_none());

    let too_many = vec![
        FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        };
        MAX_FILTER_COUNT + 1
    ];
    let count_error = expect_error(
        validate_filter_identity(&too_many),
        "excess filter count must be rejected",
    )?;
    assert_eq!(count_error, FilterError::FilterCountExceeded);
    assert_eq!(
        count_error.to_string(),
        "filter pipeline exceeds the supported filter count"
    );
    assert!(Error::source(&count_error).is_none());

    let empty_range = expect_error(
        PlaybackSelection::from_endpoints(Some(5), Some(5)),
        "empty playback selection must be rejected",
    )?;
    assert_eq!(
        empty_range,
        PlaybackSelectionError::EmptyRange {
            start_us: 5,
            end_us_exclusive: 5
        }
    );
    assert_eq!(
        empty_range.to_string(),
        "The playback in point must come before the exclusive out point."
    );
    assert!(Error::source(&empty_range).is_none());

    let slow_rate = expect_error(
        validate_playback_rate(0.09),
        "slow playback rate must be rejected",
    )?;
    assert_eq!(slow_rate, PlaybackRateError);
    assert_eq!(
        slow_rate.to_string(),
        "Playback speed must be between 0.1x and 2x."
    );
    assert!(Error::source(&slow_rate).is_none());
    assert_eq!(validate_playback_rate(0.1)?, 0.1);
    assert_eq!(validate_playback_rate(2.0)?, 2.0);
    assert_eq!(validate_playback_rate(f64::NAN), Err(PlaybackRateError));
    Ok(())
}

#[test]
fn preview_errors_are_typed_and_failed_updates_leave_state_unchanged() -> TestResult<()> {
    let zero_accumulation = expect_error(
        NativePreview::new(320, 240, 0),
        "zero preview accumulation must be rejected",
    )?;
    assert_eq!(
        zero_accumulation,
        PreviewError::AccumulationOutOfRange { accumulation_ms: 0 }
    );
    assert_eq!(
        zero_accumulation.to_string(),
        "accumulation-ms must be between 1 and 10000"
    );
    assert!(Error::source(&zero_accumulation).is_none());

    let zero_geometry = expect_error(
        NativePreview::new(0, 240, 20),
        "zero sensor geometry must be rejected",
    )?;
    assert_eq!(zero_geometry, PreviewError::SensorDimensionsNotPositive);
    assert_eq!(
        zero_geometry.to_string(),
        "sensor dimensions must be positive"
    );

    let mut preview = NativePreview::new(320, 240, 20)?;
    assert_eq!(preview.stats().accumulation_ms, 20);
    let rejected = expect_error(
        preview.set_accumulation_ms(0),
        "preview accumulation update must reject zero",
    )?;
    assert_eq!(
        rejected,
        PreviewError::AccumulationOutOfRange { accumulation_ms: 0 }
    );
    assert_eq!(preview.stats().accumulation_ms, 20);
    preview.set_accumulation_ms(30)?;
    assert_eq!(preview.stats().accumulation_ms, 30);

    let metal = PreviewError::Metal(MetalError::ClearFailed);
    assert_eq!(
        metal.to_string(),
        "Metal preview histograms could not be cleared"
    );
    assert_eq!(metal, PreviewError::from(MetalError::ClearFailed));
    Ok(())
}

#[test]
fn protocol_boundaries_and_decode_errors_preserve_typed_classification() -> TestResult<()> {
    let short_length = expect_error(
        declared_packet_length([0_u8; 4]),
        "zero packet prefix length must be rejected",
    )?;
    assert_eq!(short_length, ProtocolError::InvalidLength);
    assert_eq!(short_length.to_string(), contracts::PROTOCOL_INVALID_LENGTH);
    assert!(Error::source(&short_length).is_none());

    let oversized_prefix = with_context(u32::try_from(MAX_ENVELOPE_BYTES + 1), || {
        "packet length bound must fit u32".to_owned()
    })?
    .to_le_bytes();
    let large_length = expect_error(
        declared_packet_length(oversized_prefix),
        "oversized packet prefix length must be rejected",
    )?;
    assert_eq!(large_length, ProtocolError::TooLarge);
    assert_eq!(large_length.to_string(), contracts::PROTOCOL_TOO_LARGE);
    assert!(Error::source(&large_length).is_none());

    let short_packet = expect_error(
        decode_envelope(&[0_u8; 4]),
        "short envelope must be rejected",
    )?;
    assert_eq!(short_packet, ProtocolError::InvalidLength);
    assert_eq!(short_packet.to_string(), contracts::PROTOCOL_INVALID_LENGTH);

    let oversized_packet = vec![0_u8; MAX_ENVELOPE_PACKET_BYTES + 1];
    let oversized = expect_error(
        decode_envelope(&oversized_packet),
        "oversized envelope must be rejected",
    )?;
    assert_eq!(oversized, ProtocolError::TooLarge);
    assert_eq!(oversized.to_string(), contracts::PROTOCOL_TOO_LARGE);

    let mut bad_identifier = Vec::new();
    bad_identifier.extend_from_slice(&8_u32.to_le_bytes());
    bad_identifier.extend_from_slice(&[0_u8; 8]);
    let invalid_payload = expect_error(
        decode_envelope(&bad_identifier),
        "envelope without PCAP identifier must be rejected",
    )?;
    assert!(
        matches!(&invalid_payload, ProtocolError::InvalidIdentifier),
        "unexpected envelope error: {invalid_payload:?}"
    );
    assert_eq!(
        invalid_payload.to_string(),
        contracts::PROTOCOL_INVALID_PAYLOAD
    );
    assert!(Error::source(&invalid_payload).is_none());

    let truncated_worker = expect_error(
        replay_protocol::decode_worker_message(&[0_u8; 3]),
        "truncated worker packet must be rejected",
    )?;
    assert_eq!(truncated_worker.category, DiagnosticCategory::Protocol);
    assert!(truncated_worker.fatal);
    assert_eq!(truncated_worker.message, contracts::PROTOCOL_INVALID_LENGTH);

    let mut oversized_worker = Vec::new();
    oversized_worker.extend_from_slice(&u32::MAX.to_le_bytes());
    oversized_worker.extend_from_slice(&[0_u8; 8]);
    let too_large_worker = expect_error(
        replay_protocol::decode_worker_message(&oversized_worker),
        "oversized worker packet must be rejected",
    )?;
    assert_eq!(too_large_worker.category, DiagnosticCategory::Protocol);
    assert!(too_large_worker.fatal);
    assert_eq!(too_large_worker.message, contracts::PROTOCOL_TOO_LARGE);

    let unknown_command = replay_protocol::encode_command(CommandKind(250))?;
    let control_error = expect_error(
        replay_protocol::decode_control(&unknown_command),
        "unknown command kind must be rejected",
    )?;
    assert_eq!(control_error.category, DiagnosticCategory::Command);
    assert!(!control_error.fatal);
    assert_eq!(control_error.message, contracts::UNKNOWN_COMMAND_KIND);
    Ok(())
}

#[test]
fn clip_errors_preserve_contract_messages_and_typed_sources() -> TestResult<()> {
    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    assert_send_sync_static::<replay_clip::ClipError>();
    let cancelled = replay_clip::ClipError::Cancelled;
    assert_eq!(cancelled.to_string(), contracts::CLIP_EXPORT_CANCELLED);
    assert!(Error::source(&cancelled).is_none());

    let invalid = replay_clip::ClipError::InvalidDeviceAttachment {
        source: replay_protocol::ReplayProtocolError::DeviceAttachmentPayload,
    };
    assert_eq!(
        invalid.to_string(),
        "invalid device attachment: device attachment is not a SessionReady packet"
    );
    let invalid_source = source(&invalid)?;
    assert!(matches!(
        invalid_source.downcast_ref::<replay_protocol::ReplayProtocolError>(),
        Some(replay_protocol::ReplayProtocolError::DeviceAttachmentPayload)
    ));

    let overwrite = replay_clip::ClipError::OutputExists {
        source: io::Error::new(io::ErrorKind::AlreadyExists, "clip target exists"),
    };
    assert_eq!(overwrite.to_string(), "clip target exists");
    let overwrite_source = io_source(&overwrite)?;
    assert_eq!(overwrite_source.kind(), io::ErrorKind::AlreadyExists);

    let replay = replay_clip::ClipError::ReplayRead {
        source: NativeReplayError::SourceChanged,
    };
    assert_eq!(
        replay.to_string(),
        format!(
            "{} {}",
            contracts::REPLAY_READ_FAILED_PREFIX,
            NativeReplayError::SourceChanged
        )
    );
    let replay_source = source(&replay)?;
    assert!(matches!(
        replay_source.downcast_ref::<NativeReplayError>(),
        Some(NativeReplayError::SourceChanged)
    ));

    let cleanup = replay_clip::ClipError::CleanupFailed {
        primary: Box::new(replay),
        cleanup: Box::new(replay_clip::ClipError::SyncCleanupDirectory {
            source: io::Error::new(io::ErrorKind::PermissionDenied, "cleanup directory leaf"),
        }),
    };
    assert_eq!(
        cleanup.to_string(),
        format!(
            "{} {}; cannot sync clip temporary cleanup directory: cleanup directory leaf",
            contracts::REPLAY_READ_FAILED_PREFIX,
            NativeReplayError::SourceChanged
        )
    );
    let cleanup_primary = source(&cleanup)?;
    assert!(matches!(
        cleanup_primary.downcast_ref::<replay_clip::ClipError>(),
        Some(replay_clip::ClipError::ReplayRead { .. })
    ));
    let cleanup_leaf = source(cleanup_primary)?;
    assert!(matches!(
        cleanup_leaf.downcast_ref::<NativeReplayError>(),
        Some(NativeReplayError::SourceChanged)
    ));
    Ok(())
}
