use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use event_filters::{EventFilterPipeline, FilterSpec};
use mcap::{
    Attachment, Compression, Summary, WriteOptions, Writer,
    records::{MessageHeader, Metadata},
};
use memmap2::Mmap;
use native_replay::{NativeReplayReader, ReplayOptions};
use native_stream_types::mcap_contract::{CHANNELS, EVENT_CHANNEL, MESSAGE_ENCODING};
use native_stream_types::{NativeBatch, NativeEvent, NativeTrigger};

const CHUNK_BYTES: u64 = 1024 * 1024;
const MAX_METADATA_RECORDS: usize = 8;
const MAX_METADATA_FIELDS: usize = 32;
const MAX_METADATA_TEXT: usize = 4096;
const MAX_DECODED_SENSOR_BYTES: u64 = 256 * 1024 * 1024 * 1024;
const MAX_OUTPUT_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipMode {
    OriginalEvents,
    FilteredDerived,
}

impl ClipMode {
    pub fn clip_type(self) -> &'static str {
        match self {
            Self::OriginalEvents => "original_unfiltered",
            Self::FilteredDerived => "derived_filtered",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInputIdentity {
    pub path: String,
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_ns: u64,
    pub capture_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipReceipt {
    pub input_identity: ClipInputIdentity,
    pub output_path: PathBuf,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u64,
    pub clip_type: ClipMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

#[derive(Debug)]
pub enum ClipError {
    Cancelled,
    Rejected(String),
}

impl std::fmt::Display for ClipError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("clip export was cancelled"),
            Self::Rejected(message) => formatter.write_str(message),
        }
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
    if end_us_exclusive <= start_us {
        return Err(ClipError::Rejected(
            "end_sensor_time_us_exclusive must be greater than start".into(),
        ));
    }
    if mode == ClipMode::FilteredDerived && filters.is_empty() {
        return Err(ClipError::Rejected(
            "filtered exports require at least one explicit filter".into(),
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    let input = fs::canonicalize(input).map_err(rejected)?;
    let file = File::open(&input).map_err(rejected)?;
    let metadata = file.metadata().map_err(rejected)?;
    let modified_ns = u64::try_from(metadata.mtime())
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|seconds| {
            u64::try_from(metadata.mtime_nsec())
                .ok()
                .and_then(|nanos| seconds.checked_add(nanos))
        })
        .ok_or_else(|| {
            ClipError::Rejected(
                "MCAP input modification time is outside the supported range".into(),
            )
        })?;
    let identity = ClipInputIdentity {
        path: input.to_string_lossy().into_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        size_bytes: metadata.size(),
        modified_ns,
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
    let provenance = clip_provenance(
        &identity,
        start_us,
        end_us_exclusive,
        clip_type,
        &applied_filters_json,
    );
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
        start_us,
        end_us_exclusive,
        mode,
        filters,
        source_generation,
        cancel,
        &identity,
        &preserved,
        &attachments,
        device,
        applied_filters_json.clone(),
        &mut progress,
    );
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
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
    .map_err(|error| ClipError::Rejected(format!("cannot open replay source: {error}")))?;
    let (width, height) = device;
    let mut pipeline = (mode == ClipMode::FilteredDerived)
        .then(|| EventFilterPipeline::new(width, height, filters.to_vec()))
        .transpose()
        .map_err(ClipError::Rejected)?;
    let file = File::create(temporary).map_err(rejected)?;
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
        if attachment.name != "completion.pcapmsg" {
            writer.attach(attachment).map_err(rejected)?;
        }
    }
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
        let selected_events = batch.events[selected_start..selected_end].to_vec();
        let trigger_start = batch
            .triggers
            .partition_point(|trigger| trigger.t_us < start_us);
        let trigger_end = batch
            .triggers
            .partition_point(|trigger| trigger.t_us < end_us_exclusive);
        let selected_triggers = batch.triggers[trigger_start..trigger_end].to_vec();
        let selected_events = if let Some(pipeline) = pipeline.as_mut() {
            let mut events = selected_events;
            pipeline
                .apply(&mut events, source_generation, false)
                .map_err(ClipError::Rejected)?;
            events
        } else {
            selected_events
        };
        if !selected_events.is_empty() {
            write_events(
                &mut writer,
                channels[EVENT_CHANNEL.topic],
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
                channels["/triggers"],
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
    writer
        .attach(&Attachment {
            log_time: completed,
            create_time: completed,
            name: "completion.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(capture_protocol_core::encode_session_finished(
                events_written,
                0.0,
                None,
            )),
        })
        .map_err(rejected)?;
    writer.finish().map_err(rejected)?;
    let mut inner = writer.into_inner();
    inner.flush().map_err(rejected)?;
    let file = inner
        .into_inner()
        .map_err(|error| rejected(error.to_string()))?;
    file.sync_all().map_err(rejected)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled);
    }
    fs::hard_link(temporary, output).map_err(rejected)?;
    let output_file_bytes = fs::metadata(output).map_err(rejected)?.len();
    if let Some(parent) = output.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
    let _ = fs::remove_file(temporary);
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
        let delta = u32::try_from(event.t_us.saturating_sub(base))
            .map_err(|_| ClipError::Rejected("EVB1 timestamp delta exceeds uint32".into()))?;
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
        .find(|attachment| attachment.name == "device.pcapmsg")
        .ok_or_else(|| ClipError::Rejected("MCAP is missing its device attachment".into()))?;
    let info = crate::protocol::decode_device_attachment(&device.data)
        .map_err(|error| ClipError::Rejected(format!("invalid device attachment: {error}")))?;
    Ok((info.width, info.height))
}

fn metadata_with_provenance(
    records: &[Metadata],
    provenance: BTreeMap<String, String>,
) -> Result<Vec<Metadata>, ClipError> {
    if records.len() > MAX_METADATA_RECORDS {
        return Err(ClipError::Rejected(
            "clip metadata exceeds the replay record limit".into(),
        ));
    }
    let names = records
        .iter()
        .map(|record| record.name.as_str())
        .collect::<Vec<_>>();
    let mut preserved = records
        .iter()
        .filter(|record| record.name != "run_stats")
        .cloned()
        .collect::<Vec<_>>();
    if preserved.len() + 2 <= MAX_METADATA_RECORDS {
        let mut name = "clip_provenance".to_owned();
        let mut suffix = 2;
        while names.contains(&name.as_str()) {
            name = format!("clip_provenance_{suffix}");
            suffix += 1;
        }
        preserved.push(Metadata {
            name,
            metadata: provenance,
        });
    } else {
        let bench = preserved
            .iter_mut()
            .find(|record| record.name == "bench")
            .ok_or_else(|| ClipError::Rejected("MCAP metadata has no bench record".into()))?;
        for (key, value) in provenance {
            bench.metadata.insert(format!("clip_{key}"), value);
        }
        if bench.metadata.len() > MAX_METADATA_FIELDS {
            return Err(ClipError::Rejected(
                "no bounded metadata space remains for clip provenance".into(),
            ));
        }
    }
    Ok(preserved)
}

fn clip_provenance(
    identity: &ClipInputIdentity,
    start_us: u64,
    end_us_exclusive: u64,
    clip_type: &str,
    applied_filters_json: &str,
) -> BTreeMap<String, String> {
    let mut provenance = BTreeMap::from([
        ("clip_type".into(), clip_type.to_owned()),
        (
            "selection_start_sensor_time_us".into(),
            start_us.to_string(),
        ),
        (
            "selection_end_sensor_time_us_exclusive".into(),
            end_us_exclusive.to_string(),
        ),
        (
            "selection_semantics".into(),
            "start_inclusive_end_exclusive".into(),
        ),
        ("input_path".into(), identity.path.clone()),
        ("input_device".into(), identity.device.to_string()),
        ("input_inode".into(), identity.inode.to_string()),
        ("input_size_bytes".into(), identity.size_bytes.to_string()),
        ("input_mtime_ns".into(), identity.modified_ns.to_string()),
        (
            "input_identity_method".into(),
            "resolved_path+st_dev+st_ino+st_size+st_mtime_ns; no content hash".into(),
        ),
        (
            "applied_filters_json".into(),
            applied_filters_json.to_owned(),
        ),
        (
            "derived_channels_policy".into(),
            "rates_and_frames_omitted_not_copied".into(),
        ),
        (
            "sensor_timestamp_policy".into(),
            "absolute_sensor_clock_microseconds_preserved".into(),
        ),
        (
            "mcap_log_time_policy".into(),
            "regenerated_wall_clock_nanoseconds".into(),
        ),
    ]);
    if let Some(capture_id) = &identity.capture_id {
        provenance.insert("source_capture_id".into(), capture_id.clone());
    }
    provenance
}

fn filters_json(filters: &[FilterSpec]) -> String {
    let descriptors = filters
        .iter()
        .map(|filter| match filter {
            FilterSpec::TemporalRange {
                start_us,
                end_us_exclusive,
            } => format!(
                "{{\"name\":\"TemporalRangeFilter\",\"parameters\":{{\"end_us_exclusive\":{end_us_exclusive},\"start_us\":{start_us}}}}}"
            ),
            FilterSpec::SpatialRoi {
                x_min,
                y_min,
                x_max_exclusive,
                y_max_exclusive,
            } => format!(
                "{{\"name\":\"SpatialROIFilter\",\"parameters\":{{\"x_max_exclusive\":{x_max_exclusive},\"x_min\":{x_min},\"y_max_exclusive\":{y_max_exclusive},\"y_min\":{y_min}}}}}"
            ),
            FilterSpec::Polarity {
                include_on,
                include_off,
            } => format!(
                "{{\"name\":\"PolarityFilter\",\"parameters\":{{\"include_off\":{include_off},\"include_on\":{include_on}}}}}"
            ),
            FilterSpec::PerPixelRefractory { refractory_us } => format!(
                "{{\"name\":\"PerPixelRefractoryFilter\",\"parameters\":{{\"refractory_us\":{refractory_us}}}}}"
            ),
            FilterSpec::SpatiotemporalNeighbor {
                time_window_us,
                radius_px,
                min_neighbors,
            } => format!(
                "{{\"name\":\"SpatiotemporalNeighborFilter\",\"parameters\":{{\"min_neighbors\":{min_neighbors},\"radius_px\":{radius_px},\"time_window_us\":{time_window_us}}}}}"
            ),
        })
        .collect::<Vec<_>>();
    format!("[{}]", descriptors.join(","))
}

fn temporary_path(output: &Path) -> Result<PathBuf, ClipError> {
    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());
    let unique = wallclock_ns()?;
    Ok(output.with_file_name(format!(".{name}.{}.{unique}.partial", std::process::id())))
}

fn wallclock_ns() -> Result<u64, ClipError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .map_err(|error| ClipError::Rejected(format!("system clock is invalid: {error}")))
}

fn rejected(error: impl std::fmt::Display) -> ClipError {
    ClipError::Rejected(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_replay::fixture::{FixtureConfig, write_fixture};

    #[test]
    fn export_clip_writes_a_readable_recording_with_provenance() {
        let directory = tempfile::tempdir().expect("tempdir");
        let input = directory.path().join("source.mcap");
        let output = directory.path().join("clip.mcap");
        let device = crate::protocol::DeviceInfo {
            name: "Prophesee EVK4".into(),
            serial: "clip-fixture".into(),
            width: 320,
            height: 240,
        };
        let attachment = crate::protocol::session_ready(Some(&device), 0).expect("device");
        write_fixture(
            &input,
            &FixtureConfig {
                events: 10_000,
                events_per_message: 1_000,
                trigger_interval_us: 150,
                start_us: 0,
                width: 320,
                height: 240,
                chunk_size_bytes: 64 * 1024,
                indexed: true,
                message_indexes: true,
                device_attachment: Some(attachment),
            },
        )
        .expect("fixture");
        let cancel = Arc::new(AtomicBool::new(false));
        let receipt = export_clip(
            &input,
            &output,
            1_000,
            5_000,
            ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        )
        .expect("clip export");
        assert_eq!(receipt.clip_type, ClipMode::OriginalEvents);
        assert_eq!(receipt.events_written, 4_000);
        assert_eq!(receipt.triggers_written, 27);
        let mut reader = NativeReplayReader::open(&output).expect("open clip");
        reader.index_now().expect("index clip");
        assert_eq!(reader.info().indexed_event_count, 4_000);
        assert_eq!(reader.info().indexed_trigger_count, 27);
        assert!(reader.info().device_attachment.is_some());
        let bytes = fs::read(&output).expect("read clip");
        let summary = Summary::read(&bytes).expect("summary").expect("summary");
        let names = summary
            .metadata_indexes
            .iter()
            .map(|index| mcap::read::metadata(&bytes, index).expect("metadata").name)
            .collect::<Vec<_>>();
        assert!(names.iter().any(|name| name == "bench"));
        assert!(names.iter().any(|name| name == "clip_provenance"));
        assert!(names.iter().any(|name| name == "run_stats"));
        let attachments = summary
            .attachment_indexes
            .iter()
            .map(|index| {
                mcap::read::attachment(&bytes, index)
                    .expect("attachment")
                    .name
            })
            .collect::<Vec<_>>();
        assert!(attachments.iter().any(|name| name == "completion.pcapmsg"));
        assert!(attachments.iter().any(|name| name == "device.pcapmsg"));
    }
}
