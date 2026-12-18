use super::policy::{
    CHUNK_BYTES, ClipError, ClipInputIdentity, ClipMode, ClipProgress, ClipReceipt,
    MAX_DECODED_SENSOR_BYTES, MAX_METADATA_TEXT, MAX_OUTPUT_PAYLOAD_BYTES, clip_provenance,
    filters_json, metadata_with_provenance, temporary_path, validate_export_arguments,
    wallclock_ns,
};
use super::storage::{ClipSourceMetadata, ClipStorage, ClipStorageFile, RealClipStorage};
use event_filters::{EventFilterPipeline, FilterSpec};
use mcap::{
    Attachment, Compression, Summary, WriteOptions, Writer,
    records::{MessageHeader, Metadata},
};
use memmap2::Mmap;
use native_replay::{NativeReplayReader, ReplayOptions};
use native_stream_types::mcap_contract::{
    ATTACHMENT_MEDIA_TYPE, CHANNELS, COMPLETION_ATTACHMENT_NAME, DEVICE_ATTACHMENT_NAME,
    EVENT_CHANNEL, MESSAGE_ENCODING,
};
use native_stream_types::{NativeBatch, NativeEvent, NativeTrigger};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceStamp {
    device: u64,
    inode: u64,
    size_bytes: u64,
    modified_ns: u64,
    changed_ns: u64,
}

fn unix_ns(seconds: i64, nanos: i64) -> Result<u64, ClipError> {
    let seconds = u64::try_from(seconds)
        .map_err(|source| ClipError::TimestampOutOfRange { source })?;
    let nanos =
        u64::try_from(nanos).map_err(|source| ClipError::TimestampOutOfRange { source })?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|base| base.checked_add(nanos))
        .ok_or(ClipError::TimestampOverflow)
}

fn source_stamp(metadata: ClipSourceMetadata) -> Result<SourceStamp, ClipError> {
    Ok(SourceStamp {
        device: metadata.device,
        inode: metadata.inode,
        size_bytes: metadata.size_bytes,
        modified_ns: unix_ns(metadata.modified_seconds, metadata.modified_nanoseconds)?,
        changed_ns: unix_ns(metadata.changed_seconds, metadata.changed_nanoseconds)?,
    })
}

fn parent_directory(path: &Path) -> &Path {
    match path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent,
        None => Path::new("."),
    }
}

fn cleanup_temporary<S: ClipStorage>(storage: &S, temporary: &Path, primary: ClipError) -> ClipError {
    let cleanup = match storage.remove_file(temporary) {
        Ok(()) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => Some(ClipError::RemoveCleanupTemporary { source }),
    };
    let cleanup = match cleanup {
        Some(cleanup) => Some(cleanup),
        None => match storage.sync_directory(parent_directory(temporary)) {
            Ok(()) => None,
            Err(source) => Some(ClipError::SyncCleanupDirectory { source }),
        },
    };
    match cleanup {
        Some(cleanup) => ClipError::CleanupFailed {
            primary: Box::new(primary),
            cleanup: Box::new(cleanup),
        },
        None => primary,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn export_clip(
    input: &Path,
    output: &Path,
    start_us: u64,
    end_us_exclusive: u64,
    mode: ClipMode,
    filters: &[FilterSpec],
    source_generation: u64,
    cancel: &Arc<AtomicBool>,
    progress: impl FnMut(ClipProgress),
) -> Result<ClipReceipt, ClipError> {
    export_clip_with_storage(
        &RealClipStorage,
        input,
        output,
        start_us,
        end_us_exclusive,
        mode,
        filters,
        source_generation,
        cancel,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn export_clip_with_storage<S: ClipStorage>(
    storage: &S,
    input: &Path,
    output: &Path,
    start_us: u64,
    end_us_exclusive: u64,
    mode: ClipMode,
    filters: &[FilterSpec],
    source_generation: u64,
    cancel: &Arc<AtomicBool>,
    mut progress: impl FnMut(ClipProgress),
) -> Result<ClipReceipt, ClipError> {
    let window = validate_export_arguments(start_us, end_us_exclusive, mode, filters)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    let input = fs::canonicalize(input)
        .map_err(|source| ClipError::CanonicalizeInput { source })?;
    let file = File::open(&input).map_err(|source| ClipError::OpenInput { source })?;
    let metadata = file
        .metadata()
        .map_err(|source| ClipError::ReadInputMetadata { source })?;
    let stamp = source_stamp(ClipSourceMetadata::from_fs_metadata(&metadata))?;
    let identity = ClipInputIdentity {
        path: input.to_string_lossy().into_owned(),
        device: stamp.device,
        inode: stamp.inode,
        size_bytes: stamp.size_bytes,
        modified_ns: stamp.modified_ns,
        capture_id: None,
    };
    let mmap = unsafe { Mmap::map(&file) }.map_err(|source| ClipError::MapInput { source })?;
    let summary = Summary::read(&mmap)
        .map_err(|source| ClipError::ReadMcapSummary { source })?
        .ok_or(ClipError::MissingSummary)?;
    let mut metadata_records = Vec::new();
    for index in &summary.metadata_indexes {
        metadata_records.push(
            mcap::read::metadata(&mmap, index)
                .map_err(|source| ClipError::ReadMcapMetadata { source })?,
        );
    }
    let mut attachments = Vec::new();
    for index in &summary.attachment_indexes {
        attachments.push(
            mcap::read::attachment(&mmap, index)
                .map_err(|source| ClipError::ReadMcapAttachment { source })?,
        );
    }
    let bench = metadata_records
        .iter()
        .find(|record| record.name == "bench")
        .ok_or(ClipError::MissingBenchMetadata)?;
    let capture_id = bench
        .metadata
        .get("capture_id")
        .filter(|value| !value.is_empty())
        .cloned();
    let identity = ClipInputIdentity {
        capture_id,
        ..identity
    };
    if !metadata_records
        .iter()
        .any(|record| record.name == "run_stats")
    {
        return Err(ClipError::MissingRunStatsMetadata);
    }
    let applied_filters_json = filters_json(filters);
    if applied_filters_json.len() > MAX_METADATA_TEXT {
        return Err(ClipError::FilterMetadataLimit);
    }
    let clip_type = mode.clip_type();
    let provenance = clip_provenance(&identity, window, clip_type, &applied_filters_json);
    let preserved = metadata_with_provenance(&metadata_records, provenance)?;
    let device = device_geometry(&attachments)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }

    let temporary = temporary_path(output)?;
    let result = write_clip(
        storage,
        &input,
        &temporary,
        output,
        window.start_us,
        window.end_us_exclusive,
        mode,
        filters,
        source_generation,
        cancel,
        &identity,
        &stamp,
        &preserved,
        &attachments,
        device,
        applied_filters_json.clone(),
        &mut progress,
    );
    match result {
        Ok(receipt) => Ok(receipt),
        Err(error) => Err(cleanup_temporary(storage, &temporary, error)),
    }
}

fn verify_source_identity<S: ClipStorage>(
    storage: &S,
    input: &Path,
    expected: &SourceStamp,
) -> Result<(), ClipError> {
    let metadata = storage
        .source_metadata(input)
        .map_err(|source| ClipError::ReadSourceMetadata { source })?;
    let actual = source_stamp(metadata)?;
    if actual.device != expected.device
        || actual.inode != expected.inode
        || actual.size_bytes != expected.size_bytes
        || actual.modified_ns != expected.modified_ns
        || actual.changed_ns != expected.changed_ns
    {
        return Err(ClipError::SourceChanged);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_clip<S: ClipStorage>(
    storage: &S,
    input: &Path,
    temporary: &Path,
    output: &Path,
    start_us: u64,
    end_us_exclusive: u64,
    mode: ClipMode,
    filters: &[FilterSpec],
    source_generation: u64,
    cancel: &Arc<AtomicBool>,
    identity: &ClipInputIdentity,
    stamp: &SourceStamp,
    metadata_records: &[Metadata],
    attachments: &[Attachment<'_>],
    device: (u32, u32),
    applied_filters_json: String,
    progress: &mut impl FnMut(ClipProgress),
) -> Result<ClipReceipt, ClipError> {
    let mut reader = NativeReplayReader::open_with_options(
        input,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )
    .map_err(|source| ClipError::OpenReplaySource { source })?;
    let (width, height) = device;
    let mut pipeline = match (mode == ClipMode::FilteredDerived)
        .then(|| EventFilterPipeline::new(width, height, filters.to_vec()))
        .transpose()
    {
        Ok(pipeline) => pipeline,
        Err(source) => return Err(ClipError::FilterPipeline { source }),
    };
    let file = storage
        .create_new(temporary)
        .map_err(|source| ClipError::CreateTemporary { source })?;
    let options = WriteOptions::new()
        .profile("")
        .library("Prophesee Capture Clip Export")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(CHUNK_BYTES))
        .compression_level(1);
    let mut writer = Writer::with_options(BufWriter::new(file), options)
        .map_err(|source| ClipError::CreateMcapWriter { source })?;
    let mut channels = BTreeMap::new();
    for spec in CHANNELS {
        let schema = writer
            .add_schema(spec.schema_name, MESSAGE_ENCODING, spec.schema)
            .map_err(|source| ClipError::WriteMcapSchema { source })?;
        let channel = writer
            .add_channel(schema, spec.topic, MESSAGE_ENCODING, &BTreeMap::new())
            .map_err(|source| ClipError::WriteMcapChannel { source })?;
        channels.insert(spec.topic, channel);
    }
    for record in metadata_records {
        writer
            .write_metadata(record)
            .map_err(|source| ClipError::WriteMcapMetadata { source })?;
    }
    for attachment in attachments {
        if attachment.name != COMPLETION_ATTACHMENT_NAME {
            writer
                .attach(attachment)
                .map_err(|source| ClipError::WriteMcapAttachment { source })?;
        }
    }
    let event_channel = channels
        .get(EVENT_CHANNEL.topic)
        .copied()
        .ok_or(ClipError::MissingEventChannel)?;
    let trigger_channel = channels
        .get("/triggers")
        .copied()
        .ok_or(ClipError::MissingTriggerChannel)?;
    let mut progress_state = ClipProgress {
        input_events: 0,
        input_triggers: 0,
        selected_events: 0,
        selected_triggers: 0,
        decoded_sensor_bytes: 0,
        output_payload_bytes: 0,
    };
    let mut sequence = 0_u32;
    let mut events_written = 0_u64;
    let mut triggers_written = 0_u64;
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: std::time::Instant::now(),
        health: None,
    };
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(ClipError::Cancelled);
        }
        match reader.read_batch_into(&mut batch) {
            Ok(true) => {}
            Ok(false) => break,
            Err(source) => return Err(ClipError::ReplayRead { source }),
        }
        progress_state.input_events = progress_state
            .input_events
            .saturating_add(batch.events.len() as u64);
        progress_state.input_triggers = progress_state
            .input_triggers
            .saturating_add(batch.triggers.len() as u64);
        progress_state.decoded_sensor_bytes = progress_state
            .decoded_sensor_bytes
            .saturating_add(decoded_sensor_bytes(&batch));
        if progress_state.decoded_sensor_bytes > MAX_DECODED_SENSOR_BYTES {
            return Err(ClipError::DecodedSensorBudget);
        }
        let selected_start = batch.events.partition_point(|event| event.t_us < start_us);
        let selected_end = batch
            .events
            .partition_point(|event| event.t_us < end_us_exclusive);
        let selected_events = batch
            .events
            .get(selected_start..selected_end)
            .ok_or(ClipError::InvalidEventSelection)?
            .to_vec();
        let trigger_start = batch
            .triggers
            .partition_point(|trigger| trigger.t_us < start_us);
        let trigger_end = batch
            .triggers
            .partition_point(|trigger| trigger.t_us < end_us_exclusive);
        let selected_triggers = batch
            .triggers
            .get(trigger_start..trigger_end)
            .ok_or(ClipError::InvalidTriggerSelection)?
            .to_vec();
        let selected_events = if let Some(pipeline) = pipeline.as_mut() {
            let mut events = selected_events;
            if let Err(source) = pipeline.apply(&mut events, source_generation, false) {
                return Err(ClipError::FilterApply { source });
            }
            events
        } else {
            selected_events
        };
        if !selected_events.is_empty() {
            write_events(
                &mut writer,
                event_channel,
                &mut sequence,
                &selected_events,
                &mut progress_state.output_payload_bytes,
            )?;
            events_written += selected_events.len() as u64;
            progress_state.selected_events = events_written;
        }
        for fragment in selected_triggers.chunks(8) {
            write_triggers(
                &mut writer,
                trigger_channel,
                &mut sequence,
                fragment,
                &mut progress_state.output_payload_bytes,
            )?;
        }
        triggers_written += selected_triggers.len() as u64;
        progress_state.selected_triggers = triggers_written;
        progress(progress_state.clone());
    }
    let run_stats = Metadata {
        name: "run_stats".into(),
        metadata: BTreeMap::from([
            ("events_total".into(), events_written.to_string()),
            ("triggers_total".into(), triggers_written.to_string()),
            ("sensor_width".into(), width.to_string()),
            ("sensor_height".into(), height.to_string()),
            ("rate_window_us".into(), "10000".into()),
            (
                "derived_rate_error".into(),
                "derived_channels_omitted_for_clip".into(),
            ),
        ]),
    };
    writer
        .write_metadata(&run_stats)
        .map_err(|source| ClipError::WriteMcapMetadata { source })?;
    let completed = wallclock_ns()?;
    let completion = capture_protocol_core::encode_session_finished(events_written, 0.0, None)
        .map_err(|source| ClipError::EncodeCompletion { source })?;
    writer
        .attach(&Attachment {
            log_time: completed,
            create_time: completed,
            name: COMPLETION_ATTACHMENT_NAME.into(),
            media_type: ATTACHMENT_MEDIA_TYPE.into(),
            data: Cow::Owned(completion),
        })
        .map_err(|source| ClipError::WriteMcapAttachment { source })?;
    writer
        .finish()
        .map_err(|source| ClipError::FinishMcap { source })?;
    let mut inner = writer.into_inner();
    inner
        .flush()
        .map_err(|source| ClipError::FlushOutput { source })?;
    let mut file = match inner.into_inner() {
        Ok(file) => file,
        Err(error) => {
            return Err(ClipError::FinalizeBufferedOutput {
                source: error.into_error(),
            });
        }
    };
    ClipStorageFile::sync_file(&mut file)
        .map_err(|source| ClipError::SyncOutput { source })?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    verify_source_identity(storage, input, stamp)?;
    storage.hard_link(temporary, output).map_err(|source| {
        if source.kind() == std::io::ErrorKind::AlreadyExists {
            ClipError::OutputExists { source }
        } else {
            ClipError::PublishOutput { source }
        }
    })?;
    let output_file_bytes = storage
        .output_len(output)
        .map_err(|source| ClipError::InspectOutput { source })?;
    storage
        .sync_directory(parent_directory(output))
        .map_err(|source| ClipError::SyncOutputDirectory { source })?;
    storage
        .remove_file(temporary)
        .map_err(|source| ClipError::RemovePublishedTemporary { source })?;
    storage
        .sync_directory(parent_directory(output))
        .map_err(|source| ClipError::SyncOutputDirectory { source })?;
    Ok(ClipReceipt {
        input_identity: identity.clone(),
        output_path: output.to_path_buf(),
        start_sensor_time_us: start_us,
        end_sensor_time_us_exclusive: end_us_exclusive,
        clip_type: mode,
        events_written,
        triggers_written,
        decoded_sensor_bytes: progress_state.decoded_sensor_bytes,
        output_payload_bytes: progress_state.output_payload_bytes,
        output_file_bytes,
        applied_filters_json,
    })
}

fn write_events<F: ClipStorageFile>(
    writer: &mut Writer<BufWriter<F>>,
    channel_id: u16,
    sequence: &mut u32,
    events: &[NativeEvent],
    payload_bytes: &mut u64,
) -> Result<(), ClipError> {
    let Some(first) = events.first() else {
        return Ok(());
    };
    let base = first.t_us;
    let mut payload = Vec::with_capacity(16 + events.len() * 10);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(events.len() as u32).to_le_bytes());
    payload.extend_from_slice(&base.to_le_bytes());
    for event in events {
        let delta = u32::try_from(event.t_us.saturating_sub(base))
            .map_err(|source| ClipError::EvbTimestampDelta { source })?;
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&event.x.to_le_bytes());
        payload.extend_from_slice(&event.y.to_le_bytes());
        payload.push(u8::from(event.on));
        payload.push(0);
    }
    write_payload(writer, channel_id, sequence, payload, payload_bytes)
}

fn write_triggers<F: ClipStorageFile>(
    writer: &mut Writer<BufWriter<F>>,
    channel_id: u16,
    sequence: &mut u32,
    triggers: &[NativeTrigger],
    payload_bytes: &mut u64,
) -> Result<(), ClipError> {
    if triggers.is_empty() {
        return Ok(());
    }
    let mut payload = Vec::with_capacity(12 + triggers.len() * 10);
    payload.extend_from_slice(b"TRG1");
    payload.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for trigger in triggers {
        payload.extend_from_slice(&trigger.t_us.to_le_bytes());
        payload.push(trigger.id);
        payload.push(u8::from(trigger.rising));
    }
    write_payload(writer, channel_id, sequence, payload, payload_bytes)
}

fn write_payload<F: ClipStorageFile>(
    writer: &mut Writer<BufWriter<F>>,
    channel_id: u16,
    sequence: &mut u32,
    payload: Vec<u8>,
    payload_bytes: &mut u64,
) -> Result<(), ClipError> {
    if *payload_bytes + payload.len() as u64 > MAX_OUTPUT_PAYLOAD_BYTES {
        return Err(ClipError::OutputPayloadBudget);
    }
    let log_time = wallclock_ns()?;
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id,
                sequence: *sequence,
                log_time,
                publish_time: log_time,
            },
            &payload,
        )
        .map_err(|source| ClipError::WriteMcapMessage { source })?;
    *sequence = sequence.saturating_add(1);
    *payload_bytes += payload.len() as u64;
    Ok(())
}

fn decoded_sensor_bytes(batch: &NativeBatch) -> u64 {
    (batch.events.len() as u64)
        .saturating_mul(13)
        .saturating_add((batch.triggers.len() as u64).saturating_mul(10))
}

fn device_geometry(attachments: &[Attachment<'_>]) -> Result<(u32, u32), ClipError> {
    let device = attachments
        .iter()
        .find(|attachment| attachment.name == DEVICE_ATTACHMENT_NAME)
        .ok_or(ClipError::MissingDeviceAttachment)?;
    let info = crate::protocol::decode_device_attachment(&device.data)
        .map_err(|source| ClipError::InvalidDeviceAttachment { source })?;
    Ok((info.width, info.height))
}
