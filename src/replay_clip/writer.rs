use super::policy::{
    CHUNK_BYTES, ClipError, ClipInputIdentity, ClipMode, ClipProgress, ClipReceipt,
    MAX_DECODED_SENSOR_BYTES, MAX_METADATA_TEXT, MAX_OUTPUT_PAYLOAD_BYTES, clip_provenance,
    filters_json, metadata_with_provenance, rejected, temporary_path, validate_export_arguments,
    wallclock_ns,
};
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
    os::unix::fs::MetadataExt,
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
    let seconds = match u64::try_from(seconds) {
        Ok(seconds) => seconds,
        Err(error) => {
            return Err(ClipError::Rejected(format!(
                "MCAP input timestamp is outside the supported range: {error}"
            )));
        }
    };
    let nanos = match u64::try_from(nanos) {
        Ok(nanos) => nanos,
        Err(error) => {
            return Err(ClipError::Rejected(format!(
                "MCAP input timestamp is outside the supported range: {error}"
            )));
        }
    };
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|base| base.checked_add(nanos))
        .ok_or_else(|| {
            ClipError::Rejected("MCAP input timestamp is outside the supported range".into())
        })
}

fn source_stamp(metadata: &fs::Metadata) -> Result<SourceStamp, ClipError> {
    Ok(SourceStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        size_bytes: metadata.size(),
        modified_ns: unix_ns(metadata.mtime(), metadata.mtime_nsec())?,
        changed_ns: unix_ns(metadata.ctime(), metadata.ctime_nsec())?,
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

fn sync_directory(path: &Path) -> std::io::Result<()> {
    File::open(parent_directory(path))?.sync_all()
}

fn cleanup_temporary(temporary: &Path, primary: ClipError) -> ClipError {
    let removal = fs::remove_file(temporary);
    match removal {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(cleanup) => {
            return ClipError::Rejected(format!(
                "{primary}; cannot remove clip temporary file: {cleanup}"
            ));
        }
    }
    match sync_directory(temporary) {
        Ok(()) => primary,
        Err(cleanup) => ClipError::Rejected(format!(
            "{primary}; cannot sync clip temporary cleanup directory: {cleanup}"
        )),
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
    mut progress: impl FnMut(ClipProgress),
) -> Result<ClipReceipt, ClipError> {
    let window = validate_export_arguments(start_us, end_us_exclusive, mode, filters)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    let input = fs::canonicalize(input).map_err(rejected)?;
    let file = File::open(&input).map_err(rejected)?;
    let metadata = file.metadata().map_err(rejected)?;
    let stamp = source_stamp(&metadata)?;
    let identity = ClipInputIdentity {
        path: input.to_string_lossy().into_owned(),
        device: stamp.device,
        inode: stamp.inode,
        size_bytes: stamp.size_bytes,
        modified_ns: stamp.modified_ns,
        capture_id: None,
    };
    let mmap = unsafe { Mmap::map(&file) }.map_err(rejected)?;
    let summary = Summary::read(&mmap)
        .map_err(rejected)?
        .ok_or_else(|| ClipError::Rejected("MCAP summary is missing".into()))?;
    let mut metadata_records = Vec::new();
    for index in &summary.metadata_indexes {
        metadata_records.push(mcap::read::metadata(&mmap, index).map_err(rejected)?);
    }
    let mut attachments = Vec::new();
    for index in &summary.attachment_indexes {
        attachments.push(mcap::read::attachment(&mmap, index).map_err(rejected)?);
    }
    let bench = metadata_records
        .iter()
        .find(|record| record.name == "bench")
        .ok_or_else(|| ClipError::Rejected("MCAP input has no bench metadata".into()))?;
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
        return Err(ClipError::Rejected(
            "MCAP input has no run_stats metadata".into(),
        ));
    }
    let applied_filters_json = filters_json(filters);
    if applied_filters_json.len() > MAX_METADATA_TEXT {
        return Err(ClipError::Rejected(
            "applied filter metadata exceeds the replay text limit".into(),
        ));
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
        Err(error) => Err(cleanup_temporary(&temporary, error)),
    }
}

fn verify_source_identity(input: &Path, expected: &SourceStamp) -> Result<(), ClipError> {
    let metadata = fs::metadata(input).map_err(rejected)?;
    let actual = source_stamp(&metadata)?;
    if actual.device != expected.device
        || actual.inode != expected.inode
        || actual.size_bytes != expected.size_bytes
        || actual.modified_ns != expected.modified_ns
        || actual.changed_ns != expected.changed_ns
    {
        return Err(ClipError::Rejected(
            "MCAP input changed during clip export; refusing to publish the clip".into(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_clip(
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
    let mut reader = match NativeReplayReader::open_with_options(
        input,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    ) {
        Ok(reader) => reader,
        Err(error) => {
            return Err(ClipError::Rejected(format!(
                "cannot open replay source: {error}"
            )));
        }
    };
    let (width, height) = device;
    let mut pipeline = match (mode == ClipMode::FilteredDerived)
        .then(|| EventFilterPipeline::new(width, height, filters.to_vec()))
        .transpose()
    {
        Ok(pipeline) => pipeline,
        Err(error) => return Err(rejected(error)),
    };
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(rejected)?;
    let options = WriteOptions::new()
        .profile("")
        .library("Prophesee Capture Clip Export")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(CHUNK_BYTES))
        .compression_level(1);
    let mut writer = Writer::with_options(BufWriter::new(file), options).map_err(rejected)?;
    let mut channels = BTreeMap::new();
    for spec in CHANNELS {
        let schema = writer
            .add_schema(spec.schema_name, MESSAGE_ENCODING, spec.schema)
            .map_err(rejected)?;
        let channel = writer
            .add_channel(schema, spec.topic, MESSAGE_ENCODING, &BTreeMap::new())
            .map_err(rejected)?;
        channels.insert(spec.topic, channel);
    }
    for record in metadata_records {
        writer.write_metadata(record).map_err(rejected)?;
    }
    for attachment in attachments {
        if attachment.name != COMPLETION_ATTACHMENT_NAME {
            writer.attach(attachment).map_err(rejected)?;
        }
    }
    let event_channel = channels
        .get(EVENT_CHANNEL.topic)
        .copied()
        .ok_or_else(|| ClipError::Rejected("clip event channel was not registered".into()))?;
    let trigger_channel = channels
        .get("/triggers")
        .copied()
        .ok_or_else(|| ClipError::Rejected("clip trigger channel was not registered".into()))?;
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
            Err(error) => {
                return Err(ClipError::Rejected(format!(
                    "replay read failed during clip export: {error}"
                )));
            }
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
            return Err(ClipError::Rejected(
                "decoded sensor batches exceed their byte budget".into(),
            ));
        }
        let selected_start = batch.events.partition_point(|event| event.t_us < start_us);
        let selected_end = batch
            .events
            .partition_point(|event| event.t_us < end_us_exclusive);
        let selected_events = batch
            .events
            .get(selected_start..selected_end)
            .ok_or_else(|| ClipError::Rejected("clip event selection range is invalid".into()))?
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
            .ok_or_else(|| ClipError::Rejected("clip trigger selection range is invalid".into()))?
            .to_vec();
        let selected_events = if let Some(pipeline) = pipeline.as_mut() {
            let mut events = selected_events;
            if let Err(error) = pipeline.apply(&mut events, source_generation, false) {
                return Err(rejected(error));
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
    writer.write_metadata(&run_stats).map_err(rejected)?;
    let completed = wallclock_ns()?;
    let completion =
        match capture_protocol_core::encode_session_finished(events_written, 0.0, None) {
            Ok(completion) => completion,
            Err(error) => return Err(rejected(error)),
        };
    writer
        .attach(&Attachment {
            log_time: completed,
            create_time: completed,
            name: COMPLETION_ATTACHMENT_NAME.into(),
            media_type: ATTACHMENT_MEDIA_TYPE.into(),
            data: Cow::Owned(completion),
        })
        .map_err(rejected)?;
    writer.finish().map_err(rejected)?;
    let mut inner = writer.into_inner();
    inner.flush().map_err(rejected)?;
    let file = match inner.into_inner() {
        Ok(file) => file,
        Err(error) => return Err(rejected(error)),
    };
    file.sync_all().map_err(rejected)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    verify_source_identity(input, stamp)?;
    fs::hard_link(temporary, output).map_err(rejected)?;
    let output_file_bytes = fs::metadata(output).map_err(rejected)?.len();
    sync_directory(output).map_err(rejected)?;
    fs::remove_file(temporary).map_err(rejected)?;
    if let Err(error) = sync_directory(output) {
        return Err(rejected(error));
    }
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

fn write_events(
    writer: &mut Writer<BufWriter<File>>,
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
        let delta = match u32::try_from(event.t_us.saturating_sub(base)) {
            Ok(delta) => delta,
            Err(error) => {
                return Err(ClipError::Rejected(format!(
                    "EVB1 timestamp delta exceeds uint32: {error}"
                )));
            }
        };
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&event.x.to_le_bytes());
        payload.extend_from_slice(&event.y.to_le_bytes());
        payload.push(u8::from(event.on));
        payload.push(0);
    }
    write_payload(writer, channel_id, sequence, payload, payload_bytes)
}

fn write_triggers(
    writer: &mut Writer<BufWriter<File>>,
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

fn write_payload(
    writer: &mut Writer<BufWriter<File>>,
    channel_id: u16,
    sequence: &mut u32,
    payload: Vec<u8>,
    payload_bytes: &mut u64,
) -> Result<(), ClipError> {
    if *payload_bytes + payload.len() as u64 > MAX_OUTPUT_PAYLOAD_BYTES {
        return Err(ClipError::Rejected(
            "clip exceeds its output payload budget".into(),
        ));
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
        .map_err(rejected)?;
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
        .ok_or_else(|| ClipError::Rejected("MCAP is missing its device attachment".into()))?;
    let info = match crate::protocol::decode_device_attachment(&device.data) {
        Ok(info) => info,
        Err(error) => {
            return Err(ClipError::Rejected(format!(
                "invalid device attachment: {error}"
            )));
        }
    };
    Ok((info.width, info.height))
}
