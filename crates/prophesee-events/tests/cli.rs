use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, anyhow};
use mcap::{
    Attachment, WriteOptions, Writer as McapWriter,
    records::{MessageHeader, op},
};
use native_recording::{NativeRecorder, SOURCE_KIND_METADATA_KEY};
use native_stream_types::clock::{ClockAnchor, ClockAnchorMethod, ClockDomain};
use native_stream_types::mcap_contract::CLOCK_ANCHOR_CHANNEL;
use native_stream_types::{
    LvdtBatch, LvdtChannel, LvdtSample, NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger,
};
use sha2::{Digest, Sha256};

#[path = "cli/interval_cost.rs"]
mod interval_cost;

#[path = "cli/provenance.rs"]
mod provenance;

#[path = "cli/completion_aliases.rs"]
mod completion_aliases;

#[path = "cli/signal.rs"]
mod signal;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
const EVENT_SCHEMA_NAME: &str = "speckle.events.v1";
const TRIGGER_SCHEMA_NAME: &str = "speckle.triggers.v1";
const EVENT_SCHEMA_DATA: &[u8] = b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64";
const TRIGGER_SCHEMA_DATA: &[u8] = b"TRG1:t_us:u64,id:u8,rising:u8";

fn expect_err<T, E>(result: Result<T, E>, context: &str) -> anyhow::Result<E> {
    match result {
        Ok(_) => Err(anyhow!("{context}: expected error")),
        Err(error) => Ok(error),
    }
}

struct ScratchDirectory {
    path: PathBuf,
    retained: bool,
}

impl ScratchDirectory {
    fn new(label: &str) -> anyhow::Result<Self> {
        let scratch = PathBuf::from(std::env::var_os("TMPDIR").context("scratch TMPDIR")?);
        let retained = std::env::var_os("PROPHESEE_EVENTS_TEST_ARTIFACT_ROOT").is_some();
        let root =
            std::env::var_os("PROPHESEE_EVENTS_TEST_ARTIFACT_ROOT").map_or(scratch, PathBuf::from);
        fs::create_dir_all(&root).context("create CLI test artifact root")?;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock after Unix epoch")?
            .as_nanos();
        let sequence = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "prophesee-events-{label}-{}-{unique}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).context("create isolated CLI test directory")?;
        Ok(Self { path, retained })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        if !self.retained
            && let Err(error) = fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "prophesee-events CLI test cleanup failed for {}: {error}",
                self.path.display()
            );
        }
    }
}

fn cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_prophesee-events"))
}

fn device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "prophesee-events-cli-test".into(),
        width: u16::MAX.into(),
        height: u16::MAX.into(),
    }
}

fn native_configuration() -> native_stream_types::NativeRecordingConfiguration {
    native_stream_types::NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    }
}

fn snapshot_sha256(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn recording_snapshot_packets() -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    use capture_protocol_core::configuration::{
        self, ConfigurationState, DeviceSensorConfiguration, RecordingState, TransportOptions,
        VisualizationSettings,
    };
    use capture_protocol_core::wire::{ApplyStatus, ReadbackMode, ValueOrigin};
    let state = ConfigurationState {
        session_generation: 1,
        request_id: 1,
        requested: DeviceSensorConfiguration::default(),
        current: None,
        current_origin: ValueOrigin::Unknown,
        applied: None,
        applied_origin: ValueOrigin::Unknown,
        apply_status: ApplyStatus::NotRequested,
        readback_mode: ReadbackMode::Unavailable,
        acknowledged_request_id: 0,
        transport: TransportOptions::default(),
        visualization: VisualizationSettings::default(),
        recording: RecordingState::default(),
        error: None,
    };
    let capabilities = configuration::evk4_device_capabilities("0.17.0", None)
        .context("native EVK4 capabilities fixture")?;
    Ok((
        configuration::encode_configuration_state(&state)
            .context("encode configuration-state fixture")?,
        configuration::encode_device_capabilities(&capabilities)
            .context("encode device-capabilities fixture")?,
    ))
}

fn native_configuration_with_snapshots(
    state_packet: Option<Vec<u8>>,
    capabilities_packet: Option<Vec<u8>>,
) -> native_stream_types::NativeRecordingConfiguration {
    let state_status = if state_packet.is_some() {
        "available"
    } else {
        "unavailable"
    };
    let capabilities_status = if capabilities_packet.is_some() {
        "available"
    } else {
        "unavailable"
    };
    let metadata = vec![
        (SOURCE_KIND_METADATA_KEY.into(), "synthetic".into()),
        ("configuration_state_status".into(), state_status.into()),
        (
            "configuration_state_sha256".into(),
            state_packet
                .as_deref()
                .map_or_else(|| "unavailable".into(), snapshot_sha256),
        ),
        (
            "configuration_state_missing_reason".into(),
            if state_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .into(),
        ),
        (
            "configuration_acknowledged_application_status".into(),
            state_status.into(),
        ),
        (
            "device_capabilities_status".into(),
            capabilities_status.into(),
        ),
        (
            "device_capabilities_sha256".into(),
            capabilities_packet
                .as_deref()
                .map_or_else(|| "unavailable".into(), snapshot_sha256),
        ),
        (
            "device_capabilities_missing_reason".into(),
            if capabilities_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .into(),
        ),
    ];
    let mut attachments = Vec::new();
    if let Some(packet) = state_packet {
        attachments.push((
            "configuration-state.pcapmsg".into(),
            "application/x-flatbuffers".into(),
            packet,
        ));
    }
    if let Some(packet) = capabilities_packet {
        attachments.push((
            "device-capabilities.pcapmsg".into(),
            "application/x-flatbuffers".into(),
            packet,
        ));
    }
    native_stream_types::NativeRecordingConfiguration {
        attachments,
        metadata,
    }
}

fn native_configuration_with_legacy_snapshots(
    state_packet: Option<Vec<u8>>,
    capabilities_packet: Option<Vec<u8>>,
) -> native_stream_types::NativeRecordingConfiguration {
    let mut configuration = native_configuration_with_snapshots(state_packet, capabilities_packet);
    configuration.metadata.retain(|(key, _)| {
        key != "configuration_state_missing_reason" && key != "device_capabilities_missing_reason"
    });
    configuration.metadata.extend([
        (
            "configuration_acknowledged_application_sha256".into(),
            "unavailable".into(),
        ),
        (
            "configuration_acknowledged_application_request_id".into(),
            "unavailable".into(),
        ),
    ]);
    configuration
}

fn batch(events: Vec<NativeEvent>, triggers: Vec<NativeTrigger>) -> NativeBatch {
    let mut sensor_clock_us = 0;
    if let Some(event) = events.last() {
        sensor_clock_us = sensor_clock_us.max(event.t_us);
    }
    if let Some(trigger) = triggers.last() {
        sensor_clock_us = sensor_clock_us.max(trigger.t_us);
    }
    NativeBatch {
        events,
        triggers,
        sensor_clock_us,
        received_at: std::time::Instant::now(),
        health: None,
    }
}

fn record_native(
    path: &Path,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
) -> anyhow::Result<()> {
    record_native_with_geometry(path, device(), events, triggers)
}

fn record_native_with_geometry(
    path: &Path,
    device_info: NativeDeviceInfo,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
) -> anyhow::Result<()> {
    record_native_with_configuration(path, device_info, events, triggers, &native_configuration())
}

fn record_native_with_configuration(
    path: &Path,
    device_info: NativeDeviceInfo,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    configuration: &native_stream_types::NativeRecordingConfiguration,
) -> anyhow::Result<()> {
    let mut recorder = NativeRecorder::start(path, &device_info, Some(configuration))
        .context("start actual native recording writer")?;
    if !events.is_empty() || !triggers.is_empty() {
        recorder
            .submit(std::sync::Arc::new(batch(events, triggers)))
            .context("submit actual native recording payload")?;
    }
    let receipt = recorder.finish().context("finalize actual native MCAP")?;
    assert!(receipt.bytes_written > 0);
    assert_eq!(
        fs::metadata(path).context("stat native recording")?.len(),
        receipt.bytes_written
    );
    println!(
        "native_recording={} events={} triggers={} bytes={}",
        path.display(),
        receipt.events_written,
        receipt.triggers_written,
        receipt.bytes_written
    );
    Ok(())
}

fn analysis_device(width: u32, height: u32) -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "prophesee-native-analysis-test".into(),
        width,
        height,
    }
}

fn analyze_cli(input: &Path, output: &Path, extra: &[&std::ffi::OsStr]) -> anyhow::Result<Output> {
    let mut command = Command::new(cli());
    command
        .env("PROPHESEE_EVENTS_PROGRESS", "1")
        .arg("analyze")
        .arg(input)
        .arg("--output")
        .arg(output);
    command.args(extra);
    command.output().context("run native event analysis CLI")
}

fn rerun_cli() -> anyhow::Result<PathBuf> {
    std::env::var_os("PROPHESEE_RERUN_CLI")
        .map(PathBuf::from)
        .context("PROPHESEE_RERUN_CLI must point at the pinned Rerun viewer executable")
}

fn run_rrd(arguments: &[&std::ffi::OsStr]) -> anyhow::Result<Output> {
    Command::new(rerun_cli()?)
        .args(arguments)
        .output()
        .context("run the pinned Rerun CLI against native analysis output")
}

fn rerun_entity_text(output: &Path, entity: &str) -> anyhow::Result<String> {
    let result = run_rrd(&[
        "rrd".as_ref(),
        "print".as_ref(),
        "-vvv".as_ref(),
        "--transposed".as_ref(),
        "true".as_ref(),
        "--entity".as_ref(),
        entity.as_ref(),
        output.as_os_str(),
    ])?;
    assert_success(&result, "independent Rerun entity readback");
    Ok(String::from_utf8_lossy(&result.stdout).into_owned())
}

fn assert_rrd_provenance(output: &Path, expected_fields: &[(&str, &str)]) -> anyhow::Result<()> {
    let text = rerun_entity_text(output, "analysis/provenance")?;
    for (field, value) in expected_fields {
        let expected = format!("{field}={value}");
        assert!(
            text.contains(&expected),
            "missing persisted RRD provenance field {expected}: {text}"
        );
    }
    Ok(())
}

fn read_rrd_image_lengths(output: &Path, entity: &str) -> anyhow::Result<Vec<usize>> {
    use rerun::{Image, log::LogMsg};

    let file = fs::File::open(output).context("open rerun image output")?;
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(file))
        .context("decode rerun image output")?;
    let mut lengths = Vec::new();
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) = message.context("decode rerun image message")? else {
            continue;
        };
        let chunk =
            rerun::log::Chunk::from_arrow_msg(&arrow).context("decode rerun image chunk")?;
        if chunk.entity_path().to_string() != format!("/{entity}") {
            continue;
        }
        for row in 0..chunk.num_rows() {
            let buffers = chunk
                .component_batch::<rerun::components::ImageBuffer>(
                    Image::descriptor_buffer().component,
                    row,
                )
                .context("read rerun image buffer batch")?
                .context("decode rerun image buffer batch")?;
            for buffer in buffers {
                lengths.push(buffer.0.0.len());
            }
        }
    }
    Ok(lengths)
}

fn read_rrd_entity_text(output: &Path, entity: &str) -> anyhow::Result<String> {
    use rerun::{TextLog, log::LogMsg};

    let file = fs::File::open(output).context("open rerun text output")?;
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(file))
        .context("decode rerun text output")?;
    let mut text = String::new();
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) = message.context("decode rerun text message")? else {
            continue;
        };
        let chunk = rerun::log::Chunk::from_arrow_msg(&arrow).context("decode rerun text chunk")?;
        if chunk.entity_path().to_string() != format!("/{entity}") {
            continue;
        }
        for row in 0..chunk.num_rows() {
            let values = chunk
                .component_batch::<rerun::components::Text>(
                    TextLog::descriptor_text().component,
                    row,
                )
                .context("read rerun text batch")?
                .context("decode rerun text batch")?;
            for value in values {
                text.push_str(&value.0);
                text.push('\n');
            }
        }
    }
    Ok(text)
}

fn run_cli(args: &[&std::ffi::OsStr]) -> anyhow::Result<Output> {
    Command::new(cli())
        .env("PROPHESEE_EVENTS_PROGRESS", "1")
        .args(args)
        .output()
        .context("run compiled prophesee-events CLI")
}

fn inspect(path: &Path) -> anyhow::Result<Output> {
    run_cli(&["inspect".as_ref(), path.as_os_str()])
}

fn export(input: &Path, output: &Path) -> anyhow::Result<Output> {
    run_cli(&[
        "export".as_ref(),
        input.as_os_str(),
        "--output".as_ref(),
        output.as_os_str(),
    ])
}

fn assert_progress_stages(output: &Output, expected_stages: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in expected_stages {
        assert!(
            stderr.lines().any(|line| {
                let mut fields = line.split('\t');
                fields.next() == Some("PCAP_EVENT_PROGRESS")
                    && fields.next() == Some(expected)
                    && fields
                        .next()
                        .is_some_and(|value| value.parse::<u64>().is_ok())
                    && fields
                        .next()
                        .is_some_and(|value| value.parse::<u64>().is_ok())
                    && fields.next().is_none()
            }),
            "missing structured {expected} progress in CLI stderr: {stderr}"
        );
    }
}

fn device_attachment_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let name = builder.create_string("synthetic-labeled-fixture");
    let serial = builder.create_string("prophesee-events-cli-test");
    let device = prophesee_events::wire::Device::create(
        &mut builder,
        &prophesee_events::wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width,
            height,
            error: None,
        },
    );
    let ready = prophesee_events::wire::SessionReady::create(
        &mut builder,
        &prophesee_events::wire::SessionReadyArgs {
            source: prophesee_events::wire::Source::Synthetic.into(),
            device: Some(device),
            sensor_clock_us: 0,
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version: 1,
            payload_type: prophesee_events::wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: &Output, context: &str) -> String {
    assert!(
        output.status.code().is_some_and(|code| code != 0),
        "{context} unexpectedly succeeded"
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn source_sha256(path: &Path) -> anyhow::Result<String> {
    let bytes = fs::read(path).context("read source for SHA-256")?;
    Ok(snapshot_sha256(&bytes))
}

fn npy_payload(
    path: &Path,
    expected_types: &[&str],
    record_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    let bytes = fs::read(path).with_context(|| format!("read exported NPY {}", path.display()))?;
    assert!(
        bytes.starts_with(b"\x93NUMPY"),
        "{} is not NPY",
        path.display()
    );
    let major = *bytes
        .get(6)
        .with_context(|| format!("{} NPY major version", path.display()))?;
    let (header_start, header_length): (usize, usize) = match major {
        1 => {
            let length_bytes: [u8; 2] = bytes
                .get(8..10)
                .with_context(|| format!("{} NPY v1 header length", path.display()))?
                .try_into()
                .context("NPY v1 header length width")?;
            (10, usize::from(u16::from_le_bytes(length_bytes)))
        }
        2 => {
            let length_bytes: [u8; 4] = bytes
                .get(8..12)
                .with_context(|| format!("{} NPY v2 header length", path.display()))?
                .try_into()
                .context("NPY v2 header length width")?;
            (
                12,
                usize::try_from(u32::from_le_bytes(length_bytes))
                    .context("NPY header length fits usize")?,
            )
        }
        version => return Err(anyhow!("unsupported NPY major version {version}")),
    };
    let header_end = header_start
        .checked_add(header_length)
        .context("NPY header length overflow")?;
    let header = std::str::from_utf8(
        bytes
            .get(header_start..header_end)
            .with_context(|| format!("{} NPY header bounds", path.display()))?,
    )
    .with_context(|| format!("{} NPY header is UTF-8", path.display()))?;
    for expected in expected_types {
        assert!(
            header.contains(expected),
            "{} NPY header lacks {expected}: {header}",
            path.display()
        );
    }
    let data = bytes
        .get(header_end..)
        .with_context(|| format!("{} NPY data bounds", path.display()))?
        .to_vec();
    assert_eq!(
        data.len() % record_bytes,
        0,
        "{} NPY payload is not an integral record array",
        path.display()
    );
    Ok(data)
}

fn verify_export_readback(
    input: &Path,
    output_dir: &Path,
    expected_events: &[NativeEvent],
    expected_triggers: &[NativeTrigger],
    expect_no_summary: bool,
) -> anyhow::Result<()> {
    let event_data = npy_payload(
        &output_dir.join("events.npy"),
        &["'t'", "'x'", "'y'", "'on'", "'<u8'", "'<u2'", "'|b1'"],
        13,
    )?;
    assert_eq!(event_data.len() / 13, expected_events.len());
    for (record, expected) in event_data.as_chunks::<13>().0.iter().zip(expected_events) {
        let [t0, t1, t2, t3, t4, t5, t6, t7, x0, x1, y0, y1, on] = *record;
        let observed = (
            u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            u16::from_le_bytes([x0, x1]),
            u16::from_le_bytes([y0, y1]),
            on != 0,
        );
        assert_eq!(
            observed,
            (expected.t_us, expected.x, expected.y, expected.on)
        );
    }
    let trigger_data = npy_payload(
        &output_dir.join("triggers.npy"),
        &["'t'", "'ids'", "'rising'", "'|u1'", "'|b1'"],
        10,
    )?;
    assert_eq!(trigger_data.len() / 10, expected_triggers.len());
    for (record, expected) in trigger_data
        .as_chunks::<10>()
        .0
        .iter()
        .zip(expected_triggers)
    {
        let [t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = *record;
        let observed = (
            u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            id,
            rising != 0,
        );
        assert_eq!(observed, (expected.t_us, expected.id, expected.rising));
    }
    let metadata =
        fs::read_to_string(output_dir.join("metadata.json")).context("read export metadata")?;
    assert!(metadata.contains("\"sensor_time_unit\": \"microseconds\""));
    assert!(metadata.contains("\"sensor_time_domain\": \"absolute sensor clock\""));
    assert!(metadata.contains(&format!(
        "\"events\": {{\"file\": \"events.npy\", \"dtype\": [\"t:<u8\", \"x:<u2\", \"y:<u2\", \"on:bool\"], \"count\": \"{}\"",
        expected_events.len()
    )));
    assert!(metadata.contains(&format!(
        "\"triggers\": {{\"file\": \"triggers.npy\", \"dtype\": [\"t:<u8\", \"ids:u1\", \"rising:bool\"], \"count\": \"{}\"",
        expected_triggers.len()
    )));
    assert!(!output_dir.join("INCOMPLETE.txt").exists());
    let source = fs::read(input).context("read exported MCAP source")?;
    let summary = mcap::Summary::read(&source).context("read MCAP summary")?;
    assert_eq!(summary.is_some(), !expect_no_summary);
    let messages = mcap::MessageStream::new(&source)
        .context("open exported MCAP source")?
        .count();
    println!(
        "export_readback={} events={} triggers={} mcap_messages={messages} summary={}",
        output_dir.display(),
        expected_events.len(),
        expected_triggers.len(),
        if summary.is_some() { "present" } else { "none" }
    );
    Ok(())
}

fn write_unindexed_mcap(
    path: &Path,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
) -> anyhow::Result<()> {
    write_fixture_mcap(path, events, triggers, false, "unindexed_mcap")
}

fn write_uncompressed_chunked_mcap(
    path: &Path,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
) -> anyhow::Result<()> {
    write_fixture_mcap(path, events, triggers, true, "uncompressed_chunked_mcap")
}

fn write_fixture_mcap(
    path: &Path,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
    use_chunks: bool,
    label: &str,
) -> anyhow::Result<()> {
    let file = File::create(path).context("create unindexed MCAP fixture")?;
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new()
            .compression(None)
            .use_chunks(use_chunks)
            .emit_summary_records(false)
            .emit_summary_offsets(false),
    )
    .context("create unindexed MCAP writer")?;
    let event_schema = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", EVENT_SCHEMA_DATA)
        .context("register event schema")?;
    let trigger_schema = writer
        .add_schema(TRIGGER_SCHEMA_NAME, "speckle-bin-v1", TRIGGER_SCHEMA_DATA)
        .context("register trigger schema")?;
    let event_channel = writer
        .add_channel(event_schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .context("register event channel")?;
    let trigger_channel = writer
        .add_channel(
            trigger_schema,
            "/triggers",
            "speckle-bin-v1",
            &BTreeMap::new(),
        )
        .context("register trigger channel")?;
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(u16::MAX.into(), u16::MAX.into())),
        })
        .context("write device geometry attachment")?;
    if !events.is_empty() {
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: event_channel,
                    sequence: 0,
                    log_time: 1,
                    publish_time: 1,
                },
                &encode_event_batch(events)?,
            )
            .context("write event message to unindexed MCAP")?;
    }
    if !triggers.is_empty() {
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: trigger_channel,
                    sequence: 1,
                    log_time: 2,
                    publish_time: 2,
                },
                &encode_trigger_batch(triggers),
            )
            .context("write trigger message to unindexed MCAP")?;
    }
    writer.finish().context("finalize unindexed MCAP")?;
    println!("{label}={}", path.display());
    Ok(())
}

fn write_unindexed_event_messages(
    path: &Path,
    schema_data: &[u8],
    messages: &[Vec<u8>],
) -> anyhow::Result<()> {
    write_unindexed_event_messages_with_geometry(
        path,
        schema_data,
        messages,
        u16::MAX.into(),
        u16::MAX.into(),
    )
}

fn write_unindexed_event_messages_with_geometry(
    path: &Path,
    schema_data: &[u8],
    messages: &[Vec<u8>],
    width: u32,
    height: u32,
) -> anyhow::Result<()> {
    let file = File::create(path).context("create unindexed event-message fixture")?;
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new()
            .compression(None)
            .use_chunks(false)
            .emit_summary_records(false)
            .emit_summary_offsets(false),
    )
    .context("create unindexed event-message writer")?;
    let event_schema = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", schema_data)
        .context("register event schema")?;
    let event_channel = writer
        .add_channel(event_schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .context("register event channel")?;
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(width, height)),
        })
        .context("write device geometry attachment")?;
    for (sequence, payload) in messages.iter().enumerate() {
        let log_time = sequence as u64 + 1;
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: event_channel,
                    sequence: sequence as u32,
                    log_time,
                    publish_time: log_time,
                },
                payload,
            )
            .context("write event message")?;
    }
    writer
        .finish()
        .context("finalize unindexed event-message fixture")?;
    Ok(())
}

fn write_clock_anchor_mcap(path: &Path, payloads: &[Vec<u8>]) -> anyhow::Result<()> {
    let file = File::create(path).context("create clock anchor fixture")?;
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new()
            .compression(None)
            .use_chunks(false)
            .emit_summary_records(false)
            .emit_summary_offsets(false),
    )
    .context("create clock anchor writer")?;
    let schema = writer
        .add_schema(
            CLOCK_ANCHOR_CHANNEL.schema_name,
            "speckle-bin-v1",
            CLOCK_ANCHOR_CHANNEL.schema,
        )
        .context("register clock anchor schema")?;
    let channel = writer
        .add_channel(
            schema,
            CLOCK_ANCHOR_CHANNEL.topic,
            "speckle-bin-v1",
            &BTreeMap::new(),
        )
        .context("register clock anchor channel")?;
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(u16::MAX.into(), u16::MAX.into())),
        })
        .context("write device geometry attachment")?;
    for (sequence, payload) in payloads.iter().enumerate() {
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: channel,
                    sequence: sequence as u32,
                    log_time: sequence as u64 + 1,
                    publish_time: sequence as u64 + 1,
                },
                payload,
            )
            .context("write clock anchor message")?;
    }
    writer.finish().context("finalize clock anchor fixture")?;
    Ok(())
}

fn encode_event_batch(events: &[NativeEvent]) -> anyhow::Result<Vec<u8>> {
    let base_us = events.first().map_or(0, |event| event.t_us);
    let mut payload = Vec::with_capacity(16 + events.len() * 10);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(events.len() as u32).to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    for event in events {
        let delta_us = u32::try_from(event.t_us - base_us).context("event delta fits EVB1")?;
        payload.extend_from_slice(&delta_us.to_le_bytes());
        payload.extend_from_slice(&event.x.to_le_bytes());
        payload.extend_from_slice(&event.y.to_le_bytes());
        payload.push(u8::from(event.on));
        payload.push(0);
    }
    Ok(payload)
}

fn encode_empty_event_batch(base_us: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&0_u32.to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    payload
}

fn encode_trigger_batch(triggers: &[NativeTrigger]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + triggers.len() * 10);
    payload.extend_from_slice(b"TRG1");
    payload.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for trigger in triggers {
        payload.extend_from_slice(&trigger.t_us.to_le_bytes());
        payload.push(trigger.id);
        payload.push(u8::from(trigger.rising));
    }
    payload
}

fn production_records(base_us: u64) -> (Vec<NativeEvent>, Vec<NativeTrigger>) {
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 65_534,
            y: 65_533,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 7,
            y: 9,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 400,
            x: 13,
            y: 17,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 31,
            y: 23,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 600,
            x: 255,
            y: 257,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 450,
            id: 19,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 255,
            rising: true,
        },
    ];
    (events, triggers)
}

fn corrupt_first_chunk_crc(source: &Path, destination: &Path) -> anyhow::Result<()> {
    let mut bytes = fs::read(source).context("read source for controlled CRC damage")?;
    let mut offset = 8usize;
    let found_chunk = loop {
        let opcode = *bytes.get(offset).context("find data-end record")?;
        let length_bytes: [u8; 8] = bytes
            .get(offset + 1..offset + 9)
            .context("MCAP record length field bounds")?
            .try_into()
            .context("MCAP record length field width")?;
        let length = usize::try_from(u64::from_le_bytes(length_bytes))
            .context("record length fits usize")?;
        if opcode == 0x06 {
            let crc_byte = bytes
                .get_mut(offset + 9 + 24)
                .context("chunk CRC byte bounds")?;
            *crc_byte ^= 1;
            break true;
        }
        if opcode == 0x0f {
            break false;
        }
        offset = offset
            .checked_add(9 + length)
            .context("MCAP record offset does not overflow")?;
    };
    assert!(
        found_chunk,
        "production source contains a compressed data chunk"
    );
    fs::write(destination, bytes).context("write CRC-corrupt MCAP fixture")?;
    Ok(())
}

fn top_level_record_offset(bytes: &[u8], opcode: u8) -> Option<(usize, usize)> {
    let mut offset = 8usize;
    while offset.checked_add(9)? <= bytes.len() {
        let record_opcode = *bytes.get(offset)?;
        let length_bytes: [u8; 8] = bytes.get(offset + 1..offset + 9)?.try_into().ok()?;
        let length = usize::try_from(u64::from_le_bytes(length_bytes)).ok()?;
        let end = offset.checked_add(9)?.checked_add(length)?;
        if end > bytes.len() {
            return None;
        }
        if record_opcode == opcode {
            return Some((offset, length));
        }
        offset = end;
    }
    None
}

fn corrupt_record_checksum(source: &Path, destination: &Path, opcode: u8) -> anyhow::Result<()> {
    let mut bytes = fs::read(source).context("read source for controlled checksum damage")?;
    let (record_offset, body_length) =
        top_level_record_offset(&bytes, opcode).context("find checksummed MCAP record")?;
    let checksum_offset = match opcode {
        op::ATTACHMENT => body_length
            .checked_sub(4)
            .context("attachment checksum field")?,
        op::DATA_END => 0,
        op::FOOTER => 16,
        other => return Err(anyhow!("unsupported checksum record opcode {other:#04x}")),
    };
    let start = record_offset + 9 + checksum_offset;
    let end = start + 4;
    assert!(end <= record_offset + 9 + body_length);
    let checksum: [u8; 4] = bytes
        .get(start..end)
        .context("four-byte checksum bounds")?
        .try_into()
        .context("four-byte checksum width")?;
    let previous = u32::from_le_bytes(checksum);
    bytes
        .get_mut(start..end)
        .context("four-byte checksum bounds")?
        .copy_from_slice(&(previous ^ 1).to_le_bytes());
    fs::write(destination, bytes).context("write checksum-corrupt MCAP fixture")?;
    Ok(())
}

fn truncate_file(source: &Path, destination: &Path) -> anyhow::Result<()> {
    let mut bytes = fs::read(source).context("read MCAP source for truncation")?;
    assert!(bytes.len() > 32);
    bytes.truncate(bytes.len() - 12);
    fs::write(destination, bytes).context("write truncated MCAP fixture")?;
    Ok(())
}

fn completion_attachment(bytes: &[u8], name: &str) -> anyhow::Result<Vec<u8>> {
    let summary = mcap::Summary::read(bytes)
        .context("read completion fixture summary")?
        .context("completion fixture summary")?;
    for index in &summary.attachment_indexes {
        let attachment =
            mcap::read::attachment(bytes, index).context("read completion fixture attachment")?;
        if attachment.name == name {
            return Ok(attachment.data.into_owned());
        }
    }
    Err(anyhow!("completion fixture lacks {name}"))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn rewrite_completion_fixture(
    source: &Path,
    destination: &Path,
    completion_packets: &[Vec<u8>],
    media_type: &str,
    chunks: bool,
    early: bool,
) -> anyhow::Result<()> {
    let bytes = fs::read(source).context("read completion fixture source")?;
    let summary = mcap::Summary::read(&bytes)
        .context("read completion fixture summary")?
        .context("completion fixture summary")?;
    let mut metadata = Vec::new();
    for index in &summary.metadata_indexes {
        metadata
            .push(mcap::read::metadata(&bytes, index).context("read completion fixture metadata")?);
    }
    let mut attachments = Vec::new();
    for index in &summary.attachment_indexes {
        attachments.push(
            mcap::read::attachment(&bytes, index).context("read completion fixture attachment")?,
        );
    }
    let messages = mcap::MessageStream::new(&bytes)
        .context("open completion fixture messages")?
        .collect::<Result<Vec<_>, _>>()
        .context("read completion fixture messages")?;
    let file = File::create(destination).context("create rewritten completion fixture")?;
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new().compression(None).use_chunks(chunks),
    )
    .context("create rewritten completion fixture writer")?;
    let mut schema_ids = BTreeMap::new();
    for schema in summary.schemas.values() {
        schema_ids.insert(
            schema.id,
            writer
                .add_schema(&schema.name, &schema.encoding, &schema.data)
                .context("copy completion fixture schema")?,
        );
    }
    let mut channel_ids = BTreeMap::new();
    for channel in summary.channels.values() {
        let schema = channel
            .schema
            .as_ref()
            .context("completion fixture channel schema")?;
        let schema_id = *schema_ids
            .get(&schema.id)
            .context("completion fixture schema id")?;
        channel_ids.insert(
            channel.id,
            writer
                .add_channel(
                    schema_id,
                    &channel.topic,
                    &channel.message_encoding,
                    &channel.metadata,
                )
                .context("copy completion fixture channel")?,
        );
    }
    for record in &metadata {
        writer
            .write_metadata(record)
            .context("copy completion fixture metadata")?;
    }
    for attachment in &attachments {
        if attachment.name != "completion.pcapmsg" {
            writer
                .attach(attachment)
                .context("copy non-completion fixture attachment")?;
        }
    }
    let write_completion = |writer: &mut McapWriter<File>| -> anyhow::Result<()> {
        for packet in completion_packets {
            writer
                .attach(&Attachment {
                    log_time: 0,
                    create_time: 0,
                    name: "completion.pcapmsg".into(),
                    media_type: media_type.into(),
                    data: Cow::Borrowed(packet),
                })
                .context("write completion fixture attachment")?;
        }
        Ok(())
    };
    if early {
        write_completion(&mut writer)?;
    }
    for message in messages {
        let channel_id = *channel_ids
            .get(&message.channel.id)
            .context("completion fixture channel id")?;
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id,
                    sequence: message.sequence,
                    log_time: message.log_time,
                    publish_time: message.publish_time,
                },
                &message.data,
            )
            .context("copy completion fixture message")?;
    }
    if !early {
        write_completion(&mut writer)?;
    }
    writer
        .finish()
        .context("finalize rewritten completion fixture")?;
    Ok(())
}

fn encode_finished(total_events: u64, elapsed_seconds: f64, error: Option<&str>) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let error = error.map(|text| builder.create_string(text));
    let finished = prophesee_events::wire::SessionFinished::create(
        &mut builder,
        &prophesee_events::wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error,
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version: 1,
            payload_type: prophesee_events::wire::Payload::SessionFinished,
            payload: Some(finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn unusual_finished_packet(version: u16, error: &str, missing_payload: bool) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let error = (!error.is_empty()).then(|| builder.create_string(error));
    let finished = prophesee_events::wire::SessionFinished::create(
        &mut builder,
        &prophesee_events::wire::SessionFinishedArgs {
            total_events: 3,
            elapsed_seconds: 0.25,
            error,
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version,
            payload_type: prophesee_events::wire::Payload::SessionFinished,
            payload: (!missing_payload).then(|| finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn completion_fixtures(directory: &Path) -> anyhow::Result<()> {
    let (events, triggers) = completion_records();
    let success = directory.join("success.mcap");
    record_native_with_geometry(
        &success,
        analysis_device(4, 3),
        events.clone(),
        triggers.clone(),
    )?;
    let success_bytes = fs::read(&success).context("read successful completion fixture")?;
    let completion = completion_attachment(&success_bytes, "completion.pcapmsg")?;
    let device = completion_attachment(&success_bytes, "device.pcapmsg")?;
    let failure = "injected primary admission failure";
    let flatbuffers = "application/x-flatbuffers";
    rewrite_completion_fixture(
        &success,
        &directory.join("early.mcap"),
        std::slice::from_ref(&completion),
        flatbuffers,
        true,
        true,
    )?;
    let rewrite = |name: &str, packets: Vec<Vec<u8>>, media_type: &str| -> anyhow::Result<()> {
        rewrite_completion_fixture(
            &success,
            &directory.join(name),
            &packets,
            media_type,
            true,
            false,
        )
    };
    rewrite(
        "failed.mcap",
        vec![encode_finished(3, 0.25, Some(failure))],
        flatbuffers,
    )?;
    rewrite(
        "count.mcap",
        vec![encode_finished(4, 0.25, None)],
        flatbuffers,
    )?;
    rewrite(
        "failure-count.mcap",
        vec![encode_finished(4, 0.25, Some(failure))],
        flatbuffers,
    )?;
    rewrite(
        "duplicate.mcap",
        vec![completion.clone(), completion.clone()],
        flatbuffers,
    )?;
    rewrite(
        "duplicate-failed.mcap",
        vec![completion.clone(), encode_finished(3, 0.25, Some(failure))],
        flatbuffers,
    )?;
    rewrite(
        "duplicate-malformed.mcap",
        vec![completion.clone(), b"broken".to_vec()],
        flatbuffers,
    )?;
    rewrite("malformed.mcap", vec![b"broken".to_vec()], flatbuffers)?;
    rewrite(
        "wrong-media.mcap",
        vec![completion.clone()],
        "application/octet-stream",
    )?;
    rewrite("wrong-payload.mcap", vec![device], flatbuffers)?;
    rewrite(
        "missing-payload.mcap",
        vec![unusual_finished_packet(1, "", true)],
        flatbuffers,
    )?;
    rewrite(
        "wrong-version.mcap",
        vec![unusual_finished_packet(2, "", false)],
        flatbuffers,
    )?;
    rewrite(
        "oversized-error.mcap",
        vec![unusual_finished_packet(1, &"x".repeat(32_768 + 1), false)],
        flatbuffers,
    )?;
    rewrite(
        "long-failure.mcap",
        vec![encode_finished(
            3,
            0.25,
            Some(&format!("{}failure-tail-preserved", "x".repeat(8100))),
        )],
        flatbuffers,
    )?;
    rewrite(
        "unicode-failure.mcap",
        vec![encode_finished(
            3,
            0.25,
            Some(&format!("{}!", "\u{1f43e}".repeat(8191))),
        )],
        flatbuffers,
    )?;
    for (name, elapsed) in [
        ("nan.mcap", f64::NAN),
        ("infinity.mcap", f64::INFINITY),
        ("negative.mcap", -1.0),
    ] {
        rewrite(name, vec![encode_finished(3, elapsed, None)], flatbuffers)?;
    }
    let mut wrong_identifier = completion.clone();
    wrong_identifier
        .get_mut(8..12)
        .context("completion identifier bytes")?
        .copy_from_slice(b"NOPE");
    rewrite("wrong-identifier.mcap", vec![wrong_identifier], flatbuffers)?;
    let mut wrong_prefix = completion.clone();
    wrong_prefix
        .get_mut(..4)
        .context("completion prefix bytes")?
        .fill(0);
    rewrite("wrong-prefix.mcap", vec![wrong_prefix], flatbuffers)?;
    let mut bad_root = completion.clone();
    let bad_root_length = u32::try_from(bad_root.len() + 100).context("fixture root offset")?;
    bad_root
        .get_mut(4..8)
        .context("completion root offset bytes")?
        .copy_from_slice(&bad_root_length.to_le_bytes());
    rewrite("bad-root.mcap", vec![bad_root], flatbuffers)?;
    let mut bad_utf8 = encode_finished(3, 0.25, Some("marker"));
    let marker_offset = find_bytes(&bad_utf8, b"marker").context("completion marker text")?;
    *bad_utf8
        .get_mut(marker_offset)
        .context("completion marker text byte")? = 255;
    rewrite("bad-utf8.mcap", vec![bad_utf8], flatbuffers)?;
    rewrite(
        "oversized-packet.mcap",
        vec![vec![b'x'; 4 * 1024 * 1024 + 1]],
        flatbuffers,
    )?;
    let mut damaged = success_bytes;
    let completion_offset =
        find_bytes(&damaged, &completion).context("successful completion packet")?;
    let damaged_crc_byte = damaged
        .get_mut(completion_offset + completion.len())
        .context("completion packet trailing byte")?;
    *damaged_crc_byte ^= 1;
    fs::write(directory.join("bad-crc.mcap"), damaged)
        .context("write CRC-damaged completion fixture")?;
    rewrite_completion_fixture(
        &success,
        &directory.join("legacy.mcap"),
        &[],
        flatbuffers,
        true,
        false,
    )?;
    rewrite_completion_fixture(
        &success,
        &directory.join("legacy-unchunked.mcap"),
        &[],
        flatbuffers,
        false,
        false,
    )?;
    Ok(())
}

fn completion_records() -> (Vec<NativeEvent>, Vec<NativeTrigger>) {
    (
        vec![
            NativeEvent {
                t_us: 1_000_000,
                x: 0,
                y: 0,
                on: true,
            },
            NativeEvent {
                t_us: 1_000_001,
                x: 1,
                y: 1,
                on: false,
            },
            NativeEvent {
                t_us: 1_000_001,
                x: 3,
                y: 2,
                on: true,
            },
        ],
        vec![
            NativeTrigger {
                t_us: 1_000_000,
                id: 0,
                rising: true,
            },
            NativeTrigger {
                t_us: 1_000_001,
                id: 255,
                rising: false,
            },
            NativeTrigger {
                t_us: 1_000_003,
                id: 7,
                rising: true,
            },
        ],
    )
}

#[test]
fn producer_completion_success_and_legacy_unknown_preserve_exact_records() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-success")?;
    completion_fixtures(scratch.path())?;
    let (events, triggers) = completion_records();
    for (name, status) in [
        ("success", "verified"),
        ("early", "verified"),
        ("legacy", "legacy_unknown"),
        ("legacy-unchunked", "legacy_unknown"),
    ] {
        let input = scratch.path().join(format!("{name}.mcap"));
        let original = fs::read(&input)?;
        let inspected = inspect(&input)?;
        assert_success(&inspected, name);
        let expected = format!("\"recording_completion\": {{\"status\":\"{status}\"");
        assert!(String::from_utf8_lossy(&inspected.stdout).contains(&expected));
        let exported = scratch.path().join(format!("{name}-npy"));
        assert_success(&export(&input, &exported)?, name);
        verify_export_readback(&input, &exported, &events, &triggers, false)?;
        assert!(
            fs::read_to_string(exported.join("metadata.json"))
                .context("read exported completion metadata")?
                .contains(&expected)
        );
        let observed = scratch.path().join(format!("{name}-observation.rrd"));
        let result = run_cli(&[
            "observe".as_ref(),
            input.as_os_str(),
            "--output".as_ref(),
            observed.as_os_str(),
            "--stride".as_ref(),
            "1".as_ref(),
        ])?;
        assert_success(&result, name);
        let field = format!("recording_completion.status={status}");
        assert!(String::from_utf8_lossy(&result.stdout).contains(&field));
        let observation_integrity = read_rrd_entity_text(&observed, "recording/integrity")?;
        assert!(
            observation_integrity.contains(&field),
            "{name}: missing {field} in {observation_integrity}"
        );
        let analyzed = scratch.path().join(format!("{name}-analysis.rrd"));
        let result = analyze_cli(&input, &analyzed, &[])?;
        assert_success(&result, name);
        assert!(String::from_utf8_lossy(&result.stdout).contains(&field));
        let analysis_integrity = read_rrd_entity_text(&analyzed, "analysis/integrity/status")?;
        assert!(
            analysis_integrity.contains(&field),
            "{name}: missing {field} in {analysis_integrity}"
        );
        assert_eq!(fs::read(&input)?, original);
    }
    Ok(())
}

#[test]
fn completion_markers_veto_native_readers_even_with_valid_completed_mcap() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-markers")?;
    let input = scratch.path().join("completed.mcap");
    let (events, triggers) = completion_records();
    record_native(&input, events.clone(), triggers.clone())?;
    let original = fs::read(&input)?;
    assert_success(&inspect(&input)?, "completed marker-free positive control");
    for suffix in [".incomplete", ".incomplete.recovery"] {
        for dangling in [false, true] {
            let mut marker = input.as_os_str().to_owned();
            marker.push(suffix);
            let marker = PathBuf::from(marker);
            if dangling {
                std::os::unix::fs::symlink("missing-marker-target", &marker)
                    .context("create dangling completion marker symlink")?;
            } else {
                fs::write(&marker, b"synthetic unconfirmed final sync")
                    .context("write synthetic completion marker")?;
            }
            let inspected = inspect(&input)?;
            let provenance_error = expect_err(
                prophesee_events::provenance::inspect(
                    &input,
                    &std::sync::atomic::AtomicBool::new(false),
                ),
                "incomplete marker must veto provenance inspection",
            )?;
            assert!(
                provenance_error
                    .to_string()
                    .contains("incomplete or finalization is unconfirmed")
            );
            assert!(
                assert_failure(&inspected, suffix)
                    .contains("incomplete or finalization is unconfirmed")
            );
            assert!(inspected.stdout.is_empty());
            for command in ["export", "observe", "analyze"] {
                let output = scratch
                    .path()
                    .join(format!("{command}-{suffix}-{dangling}"));
                let result = run_cli(&[
                    command.as_ref(),
                    input.as_os_str(),
                    "--output".as_ref(),
                    output.as_os_str(),
                ])?;
                assert!(
                    assert_failure(&result, command)
                        .contains("incomplete or finalization is unconfirmed")
                );
                assert!(result.stdout.is_empty());
                assert!(!output.exists());
            }
            let (rec, storage) = rerun::RecordingStreamBuilder::new("marker-veto")
                .send_properties(false)
                .memory()
                .context("create in-memory Rerun recording")?;
            let error = expect_err(
                prophesee_events::importer::stream_source(&input, rec, Default::default()),
                "incomplete marker must veto importer",
            )?;
            assert!(error.contains("incomplete or finalization is unconfirmed"));
            assert!(
                storage
                    .take()
                    .into_iter()
                    .all(|message| !matches!(message, rerun::log::LogMsg::ArrowMsg(_, _)))
            );
            assert_eq!(fs::read(&input)?, original);
            fs::remove_file(marker).context("remove completion marker")?;
        }
    }
    let output = scratch.path().join("confirmed-export");
    assert_success(&export(&input, &output)?, "confirmed marker-free export");
    verify_export_readback(&input, &output, &events, &triggers, false)?;
    assert_eq!(fs::read(&input)?, original);
    Ok(())
}

#[test]
fn producer_completion_failures_reject_every_native_output_without_changing_source()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-rejection")?;
    completion_fixtures(scratch.path())?;
    for (name, expected) in [
        ("failed", "injected primary admission failure"),
        ("count", "event_count_match=false"),
        ("failure-count", "injected primary admission failure"),
        ("duplicate", "multiple completion.pcapmsg"),
        ("duplicate-failed", "injected primary admission failure"),
        ("duplicate-malformed", "multiple completion.pcapmsg"),
        ("malformed", "packet bounds"),
        ("wrong-media", "media type"),
        ("wrong-payload", "not SessionFinished"),
        ("missing-payload", "payload"),
        ("wrong-version", "protocol version"),
        ("oversized-error", "text limit"),
        ("long-failure", "failure-tail-preserved"),
        ("unicode-failure", "incomplete recording"),
        ("nan", "finite and nonnegative"),
        ("infinity", "finite and nonnegative"),
        ("negative", "finite and nonnegative"),
        ("wrong-identifier", "identifier"),
        ("wrong-prefix", "prefix"),
        ("bad-root", "FlatBuffer"),
        ("bad-utf8", "FlatBuffer"),
        ("oversized-packet", "packet bounds"),
        ("bad-crc", "crc"),
    ] {
        let input = scratch.path().join(format!("{name}.mcap"));
        let original = fs::read(&input)?;
        let inspected = inspect(&input)?;
        let error = assert_failure(&inspected, name);
        let provenance_error = expect_err(
            prophesee_events::provenance::inspect(
                &input,
                &std::sync::atomic::AtomicBool::new(false),
            ),
            "failed completion provenance inspection",
        )?;
        assert!(
            provenance_error
                .to_string()
                .to_lowercase()
                .contains(&expected.to_lowercase()),
            "{name}: {provenance_error}"
        );
        assert!(
            error.to_lowercase().contains(&expected.to_lowercase()),
            "{name}: {error}"
        );
        assert!(
            inspected.stdout.is_empty(),
            "failed inspection published success metadata"
        );
        for command in ["export", "observe", "analyze"] {
            let output = scratch.path().join(format!("{name}-{command}"));
            let result = run_cli(&[
                command.as_ref(),
                input.as_os_str(),
                "--output".as_ref(),
                output.as_os_str(),
            ])?;
            let error = assert_failure(&result, name);
            assert!(
                error.to_lowercase().contains(&expected.to_lowercase()),
                "{name}/{command}: {error}"
            );
            assert!(
                !output.exists(),
                "{name}/{command} published rejected output"
            );
            assert!(
                result.stdout.is_empty(),
                "{name}/{command} published a success receipt"
            );
        }
        if name == "failure-count" {
            for detail in [
                "declared_events=4",
                "observed_events=3",
                "observed_triggers=3",
                "event_count_match=false",
            ] {
                assert!(error.contains(detail), "{error}");
            }
        }
        assert_eq!(fs::read(&input)?, original, "{name} source changed");
    }
    Ok(())
}

#[test]
fn importer_retains_exact_provisional_records_and_failed_completion_provenance()
-> anyhow::Result<()> {
    use prophesee_events::importer::{DisplayCoverage, stream_source};
    use rerun::{Points2D, RecordingStreamBuilder, TextLog, log::LogMsg};

    let scratch = ScratchDirectory::new("completion-importer")?;
    completion_fixtures(scratch.path())?;
    let input = scratch.path().join("failed.mcap");
    let original = fs::read(&input)?;
    let (rec, storage) = RecordingStreamBuilder::new("completion-importer-test")
        .memory()
        .context("create in-memory Rerun recording")?;
    let error = expect_err(
        stream_source(
            &input,
            rec,
            DisplayCoverage {
                stride: 1,
                ..Default::default()
            },
        ),
        "failed completion must fail the importer",
    )?;
    assert!(error.contains("injected primary admission failure"));
    let mut chunks = Vec::new();
    for message in storage.take() {
        if let LogMsg::ArrowMsg(_, arrow) = message {
            chunks.push(
                rerun::log::Chunk::from_arrow_msg(&arrow).context("decode rerun importer chunk")?,
            );
        }
    }
    let mut actual_events = Vec::new();
    let mut actual_triggers = Vec::new();
    let mut integrity = String::new();
    for chunk in chunks {
        let entity = chunk.entity_path().to_string();
        if entity == "/events/raw/plane/on" || entity == "/events/raw/plane/off" {
            let timeline = chunk
                .timelines()
                .values()
                .find(|column| column.name() == "sensor_time_us")
                .context("sensor_time_us timeline")?;
            for (row, time) in timeline.times_raw().iter().copied().enumerate() {
                let points = chunk
                    .component_batch::<rerun::components::Position2D>(
                        Points2D::descriptor_positions().component,
                        row,
                    )
                    .context("event position batch")?
                    .context("decode event position batch")?;
                for point in points {
                    let [x, y] = point.0.0;
                    actual_events.push((time as u64, x as u16, y as u16, entity.ends_with("/on")));
                }
            }
        } else if entity == "/triggers/raw/edges" || entity == "/recording/integrity" {
            for row in 0..chunk.num_rows() {
                let texts = chunk
                    .component_batch::<rerun::components::Text>(
                        TextLog::descriptor_text().component,
                        row,
                    )
                    .context("event text batch")?
                    .context("decode event text batch")?;
                for text in texts {
                    if entity == "/recording/integrity" {
                        integrity.push_str(&format!("{text:?}"));
                    } else {
                        actual_triggers.push(format!("{text:?}"));
                    }
                }
            }
        }
    }
    let (events, triggers) = completion_records();
    actual_events.sort_unstable();
    let mut expected_events = events
        .iter()
        .map(|event| (event.t_us, event.x, event.y, event.on))
        .collect::<Vec<_>>();
    expected_events.sort_unstable();
    assert_eq!(actual_events, expected_events);
    assert_eq!(actual_triggers.len(), triggers.len());
    for (text, trigger) in actual_triggers.iter().zip(triggers) {
        assert!(text.contains(&format!(
            "sensor_time_us={} id={} rising={}",
            trigger.t_us, trigger.id, trigger.rising
        )));
    }
    assert!(integrity.contains("INCOMPLETE"));
    assert!(integrity.contains("injected primary admission failure"));
    assert!(!integrity.contains("Complete source scan"));
    assert_eq!(fs::read(&input)?, original);
    Ok(())
}

#[test]
fn help_native_recording_cli_is_lossless() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("production")?;
    let help = Command::new(cli())
        .arg("--help")
        .output()
        .context("run CLI help")?;
    assert_success(&help, "CLI help");
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("export INPUT.mcap --output NEW_DIRECTORY")
    );

    let base_us = (1u64 << 63) + 123_456_789;
    let (events, triggers) = production_records(base_us);
    let input = scratch.path().join("native-recorder.mcap");
    record_native(&input, events.clone(), triggers.clone())?;
    let before = source_sha256(&input)?;
    let inspected = inspect(&input)?;
    assert_success(&inspected, "native MCAP inspect");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"count\": \"6\""));
    assert!(inspect_json.contains("\"count\": \"5\""));
    assert!(
        inspect_json.contains("\"alignment_status\": \"camera_only\""),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains("\"camera_sensor_host_anchored\": true"),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains("\"cross_modal_clock_alignment\": false"),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains("\"piezo_samples\": {\"count\": \"0\""),
        "{inspect_json}"
    );
    let exported = scratch.path().join("native-recorder-export");
    let result = export(&input, &exported)?;
    assert_success(&result, "native MCAP export");
    assert_progress_stages(&result, &["validate", "export", "finalize"]);
    assert!(String::from_utf8_lossy(&result.stdout).contains("6 events, 5 triggers"));
    verify_export_readback(&input, &exported, &events, &triggers, false)?;
    assert_eq!(
        source_sha256(&input)?,
        before,
        "CLI changed native source digest"
    );
    println!("cli_export={} source_sha256={before}", exported.display());
    Ok(())
}

#[test]
fn unindexed_native_mcap_without_summary_exports_all_records() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("unindexed")?;
    let base_us = (1u64 << 63) + 987_654_321;
    let events = vec![
        NativeEvent {
            t_us: base_us,
            x: 0,
            y: 65_534,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 42,
            x: 65_534,
            y: 0,
            on: true,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 7,
            id: 0,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 43,
            id: 255,
            rising: true,
        },
    ];
    let input = scratch.path().join("unindexed.mcap");
    write_unindexed_mcap(&input, &events, &triggers)?;
    let before = source_sha256(&input)?;
    let inspected = inspect(&input)?;
    assert_success(&inspected, "unindexed MCAP inspect");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"recording_completion\": {\"status\":\"legacy_unknown\""));
    assert!(
        inspect_json.contains("\"alignment_status\": \"unanchored\""),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains("\"camera_sensor_host_anchored\": false"),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains("\"cross_modal_clock_alignment\": false"),
        "{inspect_json}"
    );
    let output = scratch.path().join("unindexed-export");
    assert_success(&export(&input, &output)?, "unindexed MCAP export");
    verify_export_readback(&input, &output, &events, &triggers, true)?;
    assert_eq!(
        source_sha256(&input)?,
        before,
        "CLI changed unindexed source digest"
    );
    println!(
        "cli_unindexed_export={} source_sha256={before}",
        output.display()
    );
    Ok(())
}

#[test]
fn inspect_rejects_invalid_clock_anchor_payload_and_regressing_sequence() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("clock-anchors")?;
    let malformed = scratch.path().join("malformed-anchor.mcap");
    write_clock_anchor_mcap(&malformed, &[vec![0_u8; 31]])?;
    let error = assert_failure(&inspect(&malformed)?, "malformed clock anchor inspect");
    assert!(
        error.contains("invalid MCAP /clock/anchors payload"),
        "{error}"
    );

    let regressing = scratch.path().join("regressing-anchor.mcap");
    let first = ClockAnchor {
        source_domain: ClockDomain::CameraSensorUs,
        method: ClockAnchorMethod::CameraBatchReceipt,
        source_us: 200,
        host_monotonic_ns: 2_000,
        host_wall_unix_ns: Some(1_700_000_000_000_002_000),
    }
    .encode()?;
    let second = ClockAnchor {
        source_domain: ClockDomain::CameraSensorUs,
        method: ClockAnchorMethod::CameraBatchReceipt,
        source_us: 100,
        host_monotonic_ns: 1_000,
        host_wall_unix_ns: Some(1_700_000_000_000_001_000),
    }
    .encode()?;
    write_clock_anchor_mcap(&regressing, &[first.to_vec(), second.to_vec()])?;
    let error = assert_failure(&inspect(&regressing)?, "regressing clock anchor inspect");
    assert!(
        error.contains("invalid MCAP /clock/anchors sequence"),
        "{error}"
    );
    Ok(())
}

#[test]
fn uncompressed_chunked_mcap_exports_all_records() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("uncompressed-chunked")?;
    let base_us = (1_u64 << 63) + 321;
    let events = vec![
        NativeEvent {
            t_us: base_us,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 1,
            x: 3,
            y: 4,
            on: false,
        },
    ];
    let triggers = vec![NativeTrigger {
        t_us: base_us + 2,
        id: 11,
        rising: true,
    }];
    let input = scratch.path().join("uncompressed-chunked.mcap");
    write_uncompressed_chunked_mcap(&input, &events, &triggers)?;
    let bytes = fs::read(&input).context("read uncompressed chunk fixture")?;
    assert!(
        top_level_record_offset(&bytes, op::CHUNK).is_some(),
        "fixture must contain a top-level uncompressed CHUNK"
    );
    assert_success(&inspect(&input)?, "uncompressed chunked MCAP inspect");
    let output = scratch.path().join("uncompressed-chunked-export");
    assert_success(
        &export(&input, &output)?,
        "uncompressed chunked MCAP export",
    );
    verify_export_readback(&input, &output, &events, &triggers, true)?;
    Ok(())
}

#[test]
fn invalid_schema_and_regressing_sensor_time_fail_without_partial_exports() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("schema-time")?;
    let base_us = 1u64 << 63;
    let event = NativeEvent {
        t_us: base_us + 1,
        x: 1,
        y: 2,
        on: true,
    };
    let payload = encode_event_batch(&[event])?;
    let schema_input = scratch.path().join("wrong-schema.mcap");
    write_unindexed_event_messages(
        &schema_input,
        b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64 ",
        std::slice::from_ref(&payload),
    )?;
    let schema_error = assert_failure(&inspect(&schema_input)?, "schema mismatch inspect");
    assert!(
        schema_error.contains("schema does not match"),
        "unexpected schema error: {schema_error}"
    );
    let schema_output = scratch.path().join("wrong-schema-export");
    let schema_error = assert_failure(
        &export(&schema_input, &schema_output)?,
        "schema mismatch export",
    );
    assert!(schema_error.contains("schema does not match"));
    assert!(
        !schema_output.exists(),
        "schema failure left a partial destination"
    );

    let time_input = scratch.path().join("regressing-time.mcap");
    let messages = vec![
        encode_event_batch(&[NativeEvent {
            t_us: base_us + 2,
            x: 2,
            y: 3,
            on: false,
        }])?,
        encode_event_batch(&[NativeEvent {
            t_us: base_us + 1,
            x: 3,
            y: 4,
            on: true,
        }])?,
    ];
    write_unindexed_event_messages(&time_input, EVENT_SCHEMA_DATA, &messages)?;
    let time_error = assert_failure(&inspect(&time_input)?, "timestamp regression inspect");
    assert!(
        time_error.contains("sensor timestamps regress"),
        "unexpected time error: {time_error}"
    );
    let time_output = scratch.path().join("regressing-time-export");
    let time_error = assert_failure(
        &export(&time_input, &time_output)?,
        "timestamp regression export",
    );
    assert!(time_error.contains("sensor timestamps regress"));
    assert!(
        !time_output.exists(),
        "time validation failure left a partial destination"
    );
    println!("invalid_schemas=1 regressing_time_recordings=1 partial_exports=0");
    Ok(())
}

#[test]
fn empty_and_sparse_channels_export_valid_zero_length_arrays() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("sparse")?;
    let empty_input = scratch.path().join("empty.mcap");
    record_native(&empty_input, Vec::new(), Vec::new())?;
    let empty_before = source_sha256(&empty_input)?;
    let empty_output = scratch.path().join("empty-export");
    assert_success(&export(&empty_input, &empty_output)?, "empty MCAP export");
    verify_export_readback(&empty_input, &empty_output, &[], &[], false)?;
    assert_eq!(source_sha256(&empty_input)?, empty_before);

    let base_us = (1u64 << 63) + 555;
    let sparse_triggers = vec![
        NativeTrigger {
            t_us: base_us + 1,
            id: 8,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 9,
            id: 200,
            rising: false,
        },
    ];
    let sparse_input = scratch.path().join("trigger-only.mcap");
    record_native(&sparse_input, Vec::new(), sparse_triggers.clone())?;
    let sparse_before = source_sha256(&sparse_input)?;
    let sparse_output = scratch.path().join("trigger-only-export");
    assert_success(
        &export(&sparse_input, &sparse_output)?,
        "trigger-only MCAP export",
    );
    verify_export_readback(&sparse_input, &sparse_output, &[], &sparse_triggers, false)?;
    assert_eq!(source_sha256(&sparse_input)?, sparse_before);
    println!(
        "cli_empty_export={} cli_trigger_only_export={}",
        empty_output.display(),
        sparse_output.display()
    );
    Ok(())
}

#[test]
fn event_bounds_use_attached_geometry_and_empty_evb1_base_must_be_zero() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("geometry-empty-base")?;
    let out_of_bounds = scratch.path().join("out-of-bounds.mcap");
    let out_of_bounds_message = encode_event_batch(&[NativeEvent {
        t_us: 10,
        x: 2,
        y: 0,
        on: true,
    }])?;
    write_unindexed_event_messages_with_geometry(
        &out_of_bounds,
        EVENT_SCHEMA_DATA,
        &[out_of_bounds_message],
        2,
        1,
    )?;
    let geometry_error = assert_failure(
        &inspect(&out_of_bounds)?,
        "event outside attached device geometry",
    );
    assert!(
        geometry_error.contains("coordinate (2, 0) exceeds device geometry 2×1"),
        "unexpected attached-geometry error: {geometry_error}"
    );
    let rejected_export = scratch.path().join("out-of-bounds-export");
    assert_failure(
        &export(&out_of_bounds, &rejected_export)?,
        "out-of-bounds event export",
    );
    assert!(!rejected_export.exists());

    let empty_input = scratch.path().join("empty-zero-base.mcap");
    write_unindexed_event_messages(
        &empty_input,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(0)],
    )?;
    assert_success(
        &inspect(&empty_input)?,
        "canonical empty EVB1 batch with zero base timestamp",
    );
    let empty_output = scratch.path().join("empty-zero-base-export");
    assert_success(
        &export(&empty_input, &empty_output)?,
        "canonical empty EVB1 batch export",
    );
    verify_export_readback(&empty_input, &empty_output, &[], &[], true)?;

    let nonzero_base = scratch.path().join("empty-nonzero-base.mcap");
    write_unindexed_event_messages(
        &nonzero_base,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(u64::MAX)],
    )?;
    let base_error = assert_failure(
        &inspect(&nonzero_base)?,
        "empty EVB1 batch with a nonzero timestamp base",
    );
    assert!(
        base_error.contains("nonzero timestamp base"),
        "{base_error}"
    );
    let rejected_base_export = scratch.path().join("empty-nonzero-base-export");
    assert_failure(
        &export(&nonzero_base, &rejected_base_export)?,
        "empty EVB1 batch with a nonzero base export",
    );
    assert!(!rejected_base_export.exists());

    let empty_invalid_geometry = scratch.path().join("empty-invalid-geometry.mcap");
    write_unindexed_event_messages_with_geometry(
        &empty_invalid_geometry,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(0)],
        0,
        1,
    )?;
    let geometry_error = assert_failure(
        &inspect(&empty_invalid_geometry)?,
        "empty EVB1 batch with invalid attached sensor geometry",
    );
    assert!(geometry_error.contains("geometry"), "{geometry_error}");
    Ok(())
}

#[test]
fn native_writer_provenance_flows_through_sequential_analysis_readback() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-chain")?;
    let (state_packet, capabilities_packet) = recording_snapshot_packets()?;
    let configuration = native_configuration_with_snapshots(
        Some(state_packet.clone()),
        Some(capabilities_packet.clone()),
    );
    let base_us = (1_u64 << 63) + 123_456_789;
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 3,
            y: 1,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 9,
            rising: false,
        },
    ];
    let source = scratch.path().join("native-provenance.mcap");
    record_native_with_configuration(
        &source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &configuration,
    )?;
    let state_hash = snapshot_sha256(&state_packet);
    let capabilities_hash = snapshot_sha256(&capabilities_packet);
    let inspected = inspect(&source)?;
    assert_success(&inspected, "inspect native recording with provenance");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"configuration_state\":{\"status\":\"available\""));
    assert!(inspect_json.contains(&state_hash));
    assert!(inspect_json.contains("\"device_capabilities\":{\"status\":\"available\""));
    assert!(inspect_json.contains(&capabilities_hash));

    let exported = scratch.path().join("native-provenance-export");
    let export_result = export(&source, &exported)?;
    assert_success(&export_result, "export native recording with provenance");
    let export_metadata = fs::read_to_string(exported.join("metadata.json"))
        .context("read native export provenance metadata")?;
    assert!(export_metadata.contains(&state_hash));
    assert!(export_metadata.contains(&capabilities_hash));
    verify_export_readback(&source, &exported, &events, &triggers, false)?;

    let analysis = scratch.path().join("native-provenance.rrd");
    let analysis_result = analyze_cli(&source, &analysis, &[])?;
    assert_success(&analysis_result, "analyze native recording with provenance");
    assert_rrd_provenance(
        &analysis,
        &[
            ("recording_provenance.declaration", "complete"),
            ("configuration_state.status", "available"),
            ("configuration_state.sha256", state_hash.as_str()),
            ("configuration_state.missing_reason", "not_applicable"),
            (
                "configuration_state.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
            ("configuration_acknowledged_application_status", "available"),
            ("device_capabilities.status", "available"),
            ("device_capabilities.sha256", capabilities_hash.as_str()),
            ("device_capabilities.missing_reason", "not_applicable"),
            (
                "device_capabilities.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
        ],
    )?;
    Ok(())
}

#[test]
fn native_analysis_exposes_unavailable_and_legacy_unknown_provenance() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-availability")?;
    let base_us = (1u64 << 63) + 77;
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 3,
            y: 1,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 9,
            rising: false,
        },
    ];

    let unavailable_configuration = native_configuration_with_snapshots(None, None);
    let unavailable_source = scratch.path().join("unavailable.mcap");
    record_native_with_configuration(
        &unavailable_source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &unavailable_configuration,
    )?;
    let unavailable_inspect = inspect(&unavailable_source)?;
    assert_success(
        &unavailable_inspect,
        "inspect explicit unavailable provenance",
    );
    let unavailable_json = String::from_utf8_lossy(&unavailable_inspect.stdout);
    assert!(unavailable_json.contains("\"status\":\"unavailable\""));
    assert!(unavailable_json.contains("not_available_at_recording_start"));
    let unavailable_analysis = scratch.path().join("unavailable.rrd");
    let unavailable_result = analyze_cli(&unavailable_source, &unavailable_analysis, &[])?;
    assert_success(
        &unavailable_result,
        "analyze explicit unavailable provenance",
    );
    assert_rrd_provenance(
        &unavailable_analysis,
        &[
            ("recording_provenance.declaration", "complete"),
            ("configuration_state.status", "unavailable"),
            ("configuration_state.sha256", "unavailable"),
            (
                "configuration_state.missing_reason",
                "not_available_at_recording_start",
            ),
            ("configuration_state.attachment", "absent"),
            (
                "configuration_acknowledged_application_status",
                "unavailable",
            ),
            ("device_capabilities.status", "unavailable"),
            ("device_capabilities.sha256", "unavailable"),
            (
                "device_capabilities.missing_reason",
                "not_available_at_recording_start",
            ),
            ("device_capabilities.attachment", "absent"),
        ],
    )?;

    let legacy_source = scratch.path().join("legacy-no-provenance.mcap");
    write_unindexed_event_messages_with_geometry(
        &legacy_source,
        EVENT_SCHEMA_DATA,
        &[encode_event_batch(&events)?],
        4,
        2,
    )?;
    let legacy_inspect = inspect(&legacy_source)?;
    assert_success(
        &legacy_inspect,
        "inspect legacy MCAP without provenance declaration",
    );
    let legacy_json = String::from_utf8_lossy(&legacy_inspect.stdout);
    assert!(legacy_json.contains("legacy_unknown"));
    assert!(!legacy_json.contains("\"status\":\"available\""));
    let legacy_analysis = scratch.path().join("legacy-no-provenance.rrd");
    let legacy_result = analyze_cli(&legacy_source, &legacy_analysis, &[])?;
    assert_success(
        &legacy_result,
        "analyze legacy MCAP without provenance declaration",
    );
    assert_rrd_provenance(
        &legacy_analysis,
        &[
            ("recording_provenance.declaration", "legacy_unknown"),
            ("configuration_state.status", "legacy_unknown"),
            ("configuration_state.sha256", "not_declared"),
            ("configuration_state.missing_reason", "not_declared"),
            (
                "configuration_state.attachment",
                "not_declared_legacy_unknown",
            ),
            (
                "configuration_acknowledged_application_status",
                "legacy_unknown",
            ),
            ("device_capabilities.status", "legacy_unknown"),
            ("device_capabilities.sha256", "not_declared"),
            ("device_capabilities.missing_reason", "not_declared"),
            (
                "device_capabilities.attachment",
                "not_declared_legacy_unknown",
            ),
        ],
    )?;
    Ok(())
}

#[test]
fn native_analysis_accepts_legacy_recording_configuration_metadata_shape() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-legacy-shape")?;
    let (state_packet, capabilities_packet) = recording_snapshot_packets()?;
    let configuration =
        native_configuration_with_legacy_snapshots(Some(state_packet), Some(capabilities_packet));
    let state_hash = snapshot_sha256(
        configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "configuration-state.pcapmsg")
            .map(|(_, _, data)| data)
            .context("legacy configuration attachment")?,
    );
    let capabilities_hash = snapshot_sha256(
        configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "device-capabilities.pcapmsg")
            .map(|(_, _, data)| data)
            .context("legacy capabilities attachment")?,
    );
    let base_us = (1_u64 << 63) + 900;
    let events = vec![
        NativeEvent {
            t_us: base_us + 10,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 20,
            x: 3,
            y: 1,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 30,
            x: 2,
            y: 0,
            on: true,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 15,
            id: 2,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 25,
            id: 5,
            rising: false,
        },
    ];
    let source = scratch.path().join("legacy-metadata-shape.mcap");
    record_native_with_configuration(
        &source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &configuration,
    )?;

    let inspected = inspect(&source)?;
    assert_success(&inspected, "inspect legacy metadata shape");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"declaration\":\"legacy_partial\""));
    assert!(inspect_json.contains("\"status\":\"available\""));
    assert!(inspect_json.contains("\"missing_reason\":\"not_declared\""));
    assert!(inspect_json.contains(&state_hash));
    assert!(inspect_json.contains(&capabilities_hash));

    let analysis = scratch.path().join("legacy-metadata-shape.rrd");
    let analysis_result = analyze_cli(&source, &analysis, &[])?;
    assert_success(&analysis_result, "analyze legacy metadata shape");
    assert_rrd_provenance(
        &analysis,
        &[
            ("recording_provenance.declaration", "legacy_partial"),
            ("configuration_state.status", "available"),
            ("configuration_state.sha256", state_hash.as_str()),
            ("configuration_state.missing_reason", "not_declared"),
            (
                "configuration_state.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
            ("configuration_acknowledged_application_status", "available"),
            ("device_capabilities.status", "available"),
            ("device_capabilities.sha256", capabilities_hash.as_str()),
            ("device_capabilities.missing_reason", "not_declared"),
            (
                "device_capabilities.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
        ],
    )?;
    Ok(())
}

#[test]
fn live_analysis_rejects_an_rrd_output_argument() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("live-output-contract")?;
    let output = scratch.path().join("not-created.rrd");
    let viewer = scratch.path().join("Packaged Rerun.app");
    let result = run_cli(&[
        "analyze".as_ref(),
        scratch.path().join("unused.mcap").as_os_str(),
        "--viewer-app".as_ref(),
        viewer.as_os_str(),
        "--output".as_ref(),
        output.as_os_str(),
    ])?;
    let error = assert_failure(&result, "live Rerun analysis output contract");
    assert!(
        error.contains("live analysis streams to the Rerun viewer and does not accept --output"),
        "{error}"
    );
    assert!(!output.exists());
    Ok(())
}

#[test]
fn native_analysis_handles_trigger_only_input_with_registered_empty_event_channel()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("trigger-only-analysis")?;
    let source = scratch.path().join("trigger-only.mcap");
    let output = scratch.path().join("trigger-only.rrd");
    let base_us = (1_u64 << 63) + 321;
    let triggers = vec![
        NativeTrigger {
            t_us: base_us,
            id: 3,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 20_000,
            id: 7,
            rising: true,
        },
    ];
    record_native_with_geometry(&source, analysis_device(4, 2), Vec::new(), triggers)?;
    let source_before = source_sha256(&source)?;
    let result = analyze_cli(&source, &output, &[])?;
    assert_success(&result, "trigger-only native MCAP analysis");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("0 events, 2 triggers"),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?,
        "trigger-only native analysis RRD verification",
    );
    assert_eq!(source_sha256(&source)?, source_before);
    Ok(())
}

#[test]
fn native_analysis_handles_dense_events_before_a_sparse_trigger() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("sparse-trigger-analysis")?;
    let source = scratch.path().join("sparse-trigger.mcap");
    let output = scratch.path().join("sparse-trigger.rrd");
    let base_us = (1_u64 << 63) + 321;
    let event_count = 400_001_usize;
    let mut recorder = NativeRecorder::start(
        &source,
        &analysis_device(4, 2),
        Some(&native_configuration()),
    )
    .context("start sparse-trigger native recording")?;
    for start in (0..event_count).step_by(native_stream_types::MAX_NATIVE_BATCH_EVENTS) {
        let end = start
            .saturating_add(native_stream_types::MAX_NATIVE_BATCH_EVENTS)
            .min(event_count);
        let events = (start..end)
            .map(|index| NativeEvent {
                t_us: base_us + index as u64 * 10,
                x: (index % 4) as u16,
                y: ((index / 4) % 2) as u16,
                on: index % 2 == 0,
            })
            .collect();
        recorder
            .submit(std::sync::Arc::new(batch(events, Vec::new())))
            .context("submit dense events before any trigger")?;
    }
    recorder
        .submit(std::sync::Arc::new(batch(
            Vec::new(),
            vec![NativeTrigger {
                t_us: base_us + event_count as u64 * 10,
                id: 7,
                rising: true,
            }],
        )))
        .context("submit actual sparse trigger after dense events")?;
    let receipt = recorder.finish().context("finalize sparse-trigger MCAP")?;
    assert_eq!(receipt.events_written, event_count as u64);
    assert_eq!(receipt.triggers_written, 1);
    let source_before = source_sha256(&source)?;
    let result = analyze_cli(&source, &output, &[])?;
    assert_success(&result, "native dense-event sparse-trigger analysis");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("400001 events, 1 triggers"),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?,
        "sparse-trigger native analysis RRD verification",
    );
    assert_eq!(source_sha256(&source)?, source_before);
    Ok(())
}

#[test]
fn native_analysis_writes_verified_rerun_with_coverage_counts_ages_and_trigger_anchors()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("native-analysis")?;
    let source = scratch.path().join("analysis-fixture.mcap");
    let output = scratch.path().join("analysis.rrd");
    let events = vec![
        NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 20_000,
            x: 0,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 40_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 42_000,
            x: 1,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 47_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 49_000,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 91_000,
            x: 3,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 100_000,
            x: 3,
            y: 0,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: 45_000,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: 95_000,
            id: 7,
            rising: true,
        },
    ];
    record_native_with_geometry(&source, analysis_device(4, 2), events, triggers)?;
    let source_before = source_sha256(&source)?;
    let window = "10000";
    let result = analyze_cli(&source, &output, &["--window-us".as_ref(), window.as_ref()])?;
    assert_success(&result, "native MCAP analysis to Rerun");
    assert_progress_stages(&result, &["validate", "analyze", "finalize"]);
    assert!(output.is_file(), "analysis did not create an RRD file");
    assert!(output.metadata().context("stat RRD output")?.len() > 0);
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "finalized RRD retained its incomplete marker"
    );
    assert_eq!(
        source_sha256(&source)?,
        source_before,
        "analysis changed its MCAP source"
    );

    let verified = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?;
    assert_success(
        &verified,
        "Rerun CLI verification of native analysis output",
    );
    let finalized_rrd = fs::read(&output).context("read completed RRD before collision probe")?;
    let collision = analyze_cli(&source, &output, &["--window-us".as_ref(), window.as_ref()])?;
    let collision_error = assert_failure(&collision, "existing RRD output rejection");
    assert!(collision_error.contains("refusing to overwrite"));
    assert_eq!(
        fs::read(&output).context("read RRD after rejected collision")?,
        finalized_rrd
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "rejected RRD collision left an incomplete marker"
    );

    let windows_text = rerun_entity_text(&output, "events/window/status")?;
    for expected in ["partial sensor-time window", "complete sensor-time window"] {
        assert!(
            windows_text.contains(expected),
            "missing {expected:?}: {windows_text}"
        );
    }
    let on_counts = rerun_entity_text(&output, "events/window/on_events")?;
    let off_counts = rerun_entity_text(&output, "events/window/off_events")?;
    let total_rates = rerun_entity_text(&output, "events/temporal/rates/total_hz")?;
    let on_rates = rerun_entity_text(&output, "events/temporal/rates/on_hz")?;
    let off_rates = rerun_entity_text(&output, "events/temporal/rates/off_hz")?;
    let balance = rerun_entity_text(&output, "events/temporal/polarity_balance")?;
    for (name, values, expected) in [
        ("ON window counts", on_counts.as_str(), "2.0"),
        ("OFF window counts", off_counts.as_str(), "1.0"),
        ("total event rates", total_rates.as_str(), "300.0"),
        ("ON event rates", on_rates.as_str(), "200.0"),
        ("OFF event rates", off_rates.as_str(), "100.0"),
        ("polarity balance", balance.as_str(), "0.333"),
    ] {
        assert!(
            values.contains(expected),
            "missing {name}={expected}: {values}"
        );
    }
    let on_ages = rerun_entity_text(&output, "events/age_on_ms")?;
    let off_ages = rerun_entity_text(&output, "events/age_off_ms")?;
    for (polarity, points) in [("ON", &on_ages), ("OFF", &off_ages)] {
        assert!(
            points.contains("Points2D:positions"),
            "{polarity} age view has no spatial positions: {points}"
        );
        assert!(
            points.contains(&format!("{polarity} age ")),
            "{polarity} age view has no nonempty point-age labels: {points}"
        );
    }
    let on_ages = rerun_entity_text(&output, "events/age_on_ms/status")?;
    let off_ages = rerun_entity_text(&output, "events/age_off_ms/status")?;
    for expected in ["fresh=", "stale=", "unseen="] {
        assert!(
            on_ages.contains(expected),
            "ON age state {expected:?} missing: {on_ages}"
        );
        assert!(
            off_ages.contains(expected),
            "OFF age state {expected:?} missing: {off_ages}"
        );
    }
    let xyt_text = rerun_entity_text(&output, "events/xy_time/status")?;
    assert!(xyt_text.contains("complete"), "{xyt_text}");
    assert!(
        xyt_text.contains("anchor_sensor_time_us=95000"),
        "{xyt_text}"
    );
    let xy_anchor_text = rerun_entity_text(&output, "events/xy_time/anchor_sensor_time_us")?;
    assert!(
        xy_anchor_text.contains("anchor_sensor_time_us=95000"),
        "{xy_anchor_text}"
    );
    let xy_raw = rerun_entity_text(&output, "events/xy_time/raw_events")?;
    let xy_sampled = rerun_entity_text(&output, "events/xy_time/sampled_events")?;
    assert!(xy_raw.contains("8.0"), "raw XY event count: {xy_raw}");
    assert!(
        xy_sampled.contains("8.0"),
        "sampled XY event count: {xy_sampled}"
    );
    println!(
        "native_analysis_rrd={} bytes={} source_sha256={} window_status_readback=verified xyt_status_readback=verified",
        output.display(),
        output.metadata().context("stat finalized RRD")?.len(),
        source_before
    );
    Ok(())
}

#[test]
fn native_analysis_emits_bounded_full_resolution_neuromorphic_visuals() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("native-visuals")?;
    let source = scratch.path().join("visuals-fixture.mcap");
    let output = scratch.path().join("visuals.rrd");
    let events = vec![
        NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 5_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 15_000,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 25_000,
            x: 3,
            y: 1,
            on: false,
        },
        NativeEvent {
            t_us: 45_000,
            x: 0,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 55_000,
            x: 1,
            y: 1,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: 10_000,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: 40_000,
            id: 4,
            rising: true,
        },
    ];
    record_native_with_geometry(&source, analysis_device(4, 2), events, triggers)?;
    let source_before = source_sha256(&source)?;
    let result = analyze_cli(&source, &output, &[])?;
    assert_success(&result, "native neuromorphic visual analysis");
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?,
        "neuromorphic visual RRD verification",
    );
    assert!(output.metadata().context("stat visual RRD")?.len() <= 256 * 1024 * 1024);

    let on_lengths = read_rrd_image_lengths(&output, "events/frames/on")?;
    assert!(!on_lengths.is_empty(), "no full-resolution ON event frame");
    assert!(
        on_lengths.iter().all(|length| *length == 8),
        "ON frame lengths: {on_lengths:?}"
    );
    let polarity_lengths = read_rrd_image_lengths(&output, "events/frames/polarity")?;
    assert!(
        !polarity_lengths.is_empty() && polarity_lengths.iter().all(|length| *length == 24),
        "polarity frame lengths: {polarity_lengths:?}"
    );
    for entity in [
        "events/frames/off",
        "events/surface/on",
        "events/surface/off",
        "events/surface/combined",
        "events/maps/age_ms",
        "events/maps/density",
        "events/maps/rate_hz",
    ] {
        assert!(
            !read_rrd_image_lengths(&output, entity)?.is_empty(),
            "missing visualization image {entity}"
        );
    }
    let frames = read_rrd_entity_text(&output, "events/frames")?;
    assert!(frames.contains("full_resolution=true"), "{frames}");
    let surfaces = read_rrd_entity_text(&output, "events/surface/status")?;
    assert!(
        surfaces.contains("formula=exp(-(t-last_event)/tau)"),
        "{surfaces}"
    );
    assert!(surfaces.contains("tau_us="), "{surfaces}");
    let voxel = read_rrd_entity_text(&output, "events/voxel/status")?;
    assert!(voxel.contains("bins=8"), "{voxel}");
    assert!(voxel.contains("tensor_shape=8×2×4"), "{voxel}");
    let maps = read_rrd_entity_text(&output, "events/maps/status")?;
    assert!(maps.contains("age_bright=recent"), "{maps}");
    assert!(maps.contains("density_scale=log1p"), "{maps}");
    let trigger = read_rrd_entity_text(&output, "events/trigger_windows/000/status")?;
    assert!(
        trigger.contains("trigger_sensor_time_us=10000"),
        "{trigger}"
    );
    let trigger_002 = read_rrd_entity_text(&output, "events/trigger_windows/001/status")?;
    assert!(
        trigger_002.contains("trigger_sensor_time_us=40000"),
        "{trigger_002}"
    );
    let xyt = read_rrd_entity_text(&output, "events/xy_time/status")?;
    assert!(
        xyt.contains("polarity_split=events/xy_time/on|off"),
        "{xyt}"
    );
    let final_status = read_rrd_entity_text(&output, "events/visuals/status")?;
    assert!(final_status.contains("FINAL"), "{final_status}");
    assert!(
        final_status.contains("cutoff=not reached"),
        "{final_status}"
    );
    assert!(
        final_status.contains("full-resolution event frames and time surfaces"),
        "{final_status}"
    );
    assert_eq!(source_sha256(&source)?, source_before);
    let bytes = output
        .metadata()
        .context("stat finalized visual RRD")?
        .len();
    println!(
        "native_visual_rrd={} bytes={} on_frames={} polarity_frames={} status_readback=verified",
        output.display(),
        bytes,
        on_lengths.len(),
        polarity_lengths.len()
    );
    Ok(())
}

#[test]
fn native_analysis_visual_budget_cutoff_is_explicit_and_keeps_temporal_data() -> anyhow::Result<()>
{
    let scratch = ScratchDirectory::new("native-visual-cutoff")?;
    let source = scratch.path().join("visual-cutoff.mcap");
    let output = scratch.path().join("visual-cutoff.rrd");
    let events = (0..500_u64)
        .map(|index| NativeEvent {
            t_us: 1_000 + index * 20,
            x: (index % 4) as u16,
            y: ((index / 4) % 2) as u16,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    record_native_with_geometry(&source, analysis_device(4, 2), events, Vec::new())?;
    let result = analyze_cli(
        &source,
        &output,
        &["--visual-soft-budget-bytes".as_ref(), "1".as_ref()],
    )?;
    assert_success(&result, "visual budget cutoff analysis");
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?,
        "visual budget cutoff RRD verification",
    );
    let final_status = read_rrd_entity_text(&output, "events/visuals/status")?;
    assert!(
        final_status.contains("cutoff=visual soft budget reached"),
        "{final_status}"
    );
    assert!(final_status.contains("voxel_frames=0"), "{final_status}");
    assert!(final_status.contains("surface_frames=0"), "{final_status}");
    assert!(final_status.contains("map_frames=0"), "{final_status}");
    let on_lengths = read_rrd_image_lengths(&output, "events/frames/on")?;
    assert_eq!(on_lengths.len(), 1, "{on_lengths:?}");
    let on_counts = rerun_entity_text(&output, "events/window/on_events")?;
    assert!(on_counts.contains("226.0"), "{on_counts}");
    Ok(())
}

#[test]
fn native_analysis_bounds_full_resolution_visuals_at_sensor_geometry() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("native-visuals-full-res")?;
    let source = scratch.path().join("full-res-visuals.mcap");
    let output = scratch.path().join("full-res-visuals.rrd");
    let events = (0..30_000_u64)
        .map(|index| NativeEvent {
            t_us: 1_000 + index * 33,
            x: (index % 1280) as u16,
            y: ((index / 1280) % 720) as u16,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    record_native_with_geometry(&source, analysis_device(1280, 720), events, Vec::new())?;
    let source_before = source_sha256(&source)?;
    let result = analyze_cli(&source, &output, &[])?;
    assert_success(&result, "full-resolution bounded visualization analysis");
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?,
        "full-resolution visual RRD verification",
    );
    let bytes = output.metadata().context("stat full-resolution RRD")?.len();
    assert!(bytes <= 256 * 1024 * 1024, "RRD is {bytes} bytes");
    let on_lengths = read_rrd_image_lengths(&output, "events/frames/on")?;
    assert!(!on_lengths.is_empty());
    assert!(
        on_lengths.len() <= 12,
        "full-resolution frames were not bounded: {}",
        on_lengths.len()
    );
    assert!(
        on_lengths.iter().all(|length| *length == 1280 * 720),
        "ON frames are not full sensor resolution"
    );
    let polarity_lengths = read_rrd_image_lengths(&output, "events/frames/polarity")?;
    assert!(
        polarity_lengths
            .iter()
            .all(|length| *length == 1280 * 720 * 3)
    );
    let final_status = read_rrd_entity_text(&output, "events/visuals/status")?;
    assert!(
        final_status.contains("cutoff=visual soft budget reached"),
        "{final_status}"
    );
    assert!(final_status.contains("frames_logged="), "{final_status}");
    assert_eq!(source_sha256(&source)?, source_before);
    println!(
        "full_resolution_visual_rrd={} bytes={} frames={} polarity_frames={} bounded=true",
        output.display(),
        bytes,
        on_lengths.len(),
        polarity_lengths.len()
    );
    Ok(())
}

#[test]
fn native_analysis_distinguishes_disabled_empty_and_clipped_xy_time() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("xy-time-states")?;

    let empty_source = scratch.path().join("empty-analysis.mcap");
    let empty_output = scratch.path().join("empty-analysis.rrd");
    record_native_with_geometry(&empty_source, analysis_device(4, 2), Vec::new(), Vec::new())?;
    let empty_result = analyze_cli(&empty_source, &empty_output, &[])?;
    assert_success(&empty_result, "empty source native analysis");
    assert!(String::from_utf8_lossy(&empty_result.stdout).contains("XY-time=empty"));
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), empty_output.as_os_str()])?,
        "empty analysis RRD verification",
    );
    let empty_status = rerun_entity_text(&empty_output, "events/xy_time/status")?;
    assert!(
        empty_status.contains("empty: no sensor timestamps"),
        "{empty_status}"
    );

    let disabled_source = scratch.path().join("disabled-analysis.mcap");
    let disabled_output = scratch.path().join("disabled-analysis.rrd");
    record_native_with_geometry(
        &disabled_source,
        analysis_device(4, 2),
        vec![NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        }],
        Vec::new(),
    )?;
    let disabled_result = analyze_cli(
        &disabled_source,
        &disabled_output,
        &["--no-xy-time".as_ref()],
    )?;
    assert_success(&disabled_result, "disabled XY-time native analysis");
    assert!(String::from_utf8_lossy(&disabled_result.stdout).contains("XY-time=disabled"));
    assert_success(
        &run_rrd(&[
            "rrd".as_ref(),
            "verify".as_ref(),
            disabled_output.as_os_str(),
        ])?,
        "disabled XY-time RRD verification",
    );
    let disabled_status = rerun_entity_text(&disabled_output, "events/xy_time/status")?;
    assert!(
        disabled_status.contains("disabled / omitted by request"),
        "{disabled_status}"
    );

    let clipped_source = scratch.path().join("clipped-analysis.mcap");
    let clipped_output = scratch.path().join("clipped-analysis.rrd");
    let base_us = 1_000_u64;
    let events = (0..5_000_u64)
        .map(|index| NativeEvent {
            t_us: base_us + index,
            x: (index % 4) as u16,
            y: (index % 2) as u16,
            on: index % 2 == 0,
        })
        .collect();
    let triggers = vec![NativeTrigger {
        t_us: base_us + 2_500,
        id: 1,
        rising: true,
    }];
    record_native_with_geometry(&clipped_source, analysis_device(4, 2), events, triggers)?;
    let clipped_result = analyze_cli(&clipped_source, &clipped_output, &[])?;
    assert_success(&clipped_result, "clipped XY-time native analysis");
    let clipped_summary = String::from_utf8_lossy(&clipped_result.stdout);
    assert!(
        clipped_summary.contains("XY-time=clipped raw=5000 sampled=4096"),
        "{clipped_summary}"
    );
    assert_success(
        &run_rrd(&[
            "rrd".as_ref(),
            "verify".as_ref(),
            clipped_output.as_os_str(),
        ])?,
        "clipped XY-time RRD verification",
    );
    let clipped_status = rerun_entity_text(&clipped_output, "events/xy_time/status")?;
    assert!(clipped_status.contains("clipped"), "{clipped_status}");
    let raw_count = rerun_entity_text(&clipped_output, "events/xy_time/raw_events")?;
    let sampled_count = rerun_entity_text(&clipped_output, "events/xy_time/sampled_events")?;
    assert!(raw_count.contains("5000.0"), "raw XY count: {raw_count}");
    assert!(
        sampled_count.contains("4096.0"),
        "sampled XY count: {sampled_count}"
    );
    Ok(())
}

#[test]
fn export_rejects_source_mutation_between_validation_and_write_passes() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("source-mutation")?;
    let source = scratch.path().join("mutable-source.mcap");
    let output = scratch.path().join("mutable-export");
    let event_count = 200_000usize;
    let base_us = (1_u64 << 63) + 7_000_000;
    let events = (0..event_count)
        .map(|index| NativeEvent {
            t_us: base_us + index as u64,
            x: (index % 100) as u16,
            y: ((index * 7) % 100) as u16,
            on: index % 2 == 0,
        })
        .collect();
    record_native(&source, events, Vec::new())?;
    let original_length = fs::metadata(&source)
        .context("inspect immutable source before export")?
        .len();
    let mut child = Command::new(cli())
        .arg("export")
        .arg(&source)
        .arg("--output")
        .arg(&output)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn actual export CLI for mutation regression")?;
    let stderr = child.stderr.take().context("capture export progress")?;
    let mut stderr_reader = BufReader::new(stderr);
    let mut progress = String::new();
    stderr_reader
        .read_line(&mut progress)
        .context("wait for first-pass completion progress")?;
    assert!(
        progress.contains("writing bounded NPY arrays"),
        "export did not reach the second-pass boundary: {progress}"
    );
    OpenOptions::new()
        .append(true)
        .open(&source)
        .and_then(|mut file| file.write_all(&[0xA5]).and_then(|()| file.sync_all()))
        .context("mutate source after validation pass and before second-pass completion")?;
    let mut remaining_stderr = String::new();
    stderr_reader
        .read_to_string(&mut remaining_stderr)
        .context("read export validation failure")?;
    let status = child.wait().context("wait for export CLI")?;
    let error = format!("{progress}{remaining_stderr}");
    assert!(
        !status.success(),
        "changed MCAP unexpectedly exported: {error}"
    );
    assert_eq!(
        fs::metadata(&source)
            .context("inspect deliberately mutated source")?
            .len(),
        original_length + 1
    );
    assert!(
        !output.exists(),
        "failed export left a partial output directory"
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "failed export left its incomplete marker"
    );
    println!("export_source_mutation_rejected=true output_cleanup=true");
    Ok(())
}

#[test]
fn corrupt_truncated_and_existing_outputs_fail_without_partial_publication() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("invalid")?;
    let (events, triggers) = production_records((1u64 << 63) + 9_000);
    let source = scratch.path().join("valid.mcap");
    record_native(&source, events, triggers)?;
    let source_before = source_sha256(&source)?;

    let corrupt = scratch.path().join("corrupt-crc.mcap");
    corrupt_first_chunk_crc(&source, &corrupt)?;
    let crc_error = assert_failure(&inspect(&corrupt)?, "corrupt MCAP inspect");
    assert!(
        crc_error.contains("CRC"),
        "unexpected CRC error: {crc_error}"
    );
    let corrupt_output = scratch.path().join("corrupt-export");
    let crc_error = assert_failure(&export(&corrupt, &corrupt_output)?, "corrupt MCAP export");
    assert!(
        crc_error.contains("CRC"),
        "unexpected CRC export error: {crc_error}"
    );
    assert!(
        !corrupt_output.exists(),
        "corrupt export left a partial destination"
    );

    for (label, opcode) in [
        ("attachment", op::ATTACHMENT),
        ("data-section", op::DATA_END),
        ("summary-section", op::FOOTER),
    ] {
        let damaged = scratch.path().join(format!("corrupt-{label}-crc.mcap"));
        corrupt_record_checksum(&source, &damaged, opcode)?;
        let inspection_error = assert_failure(&inspect(&damaged)?, "independent MCAP CRC inspect");
        assert!(
            inspection_error.contains("CRC"),
            "{label} CRC corruption was not rejected: {inspection_error}"
        );
        let damaged_output = scratch.path().join(format!("corrupt-{label}-export"));
        let export_error = assert_failure(
            &export(&damaged, &damaged_output)?,
            "independent MCAP CRC export",
        );
        assert!(
            export_error.contains("CRC"),
            "{label} CRC export was not rejected: {export_error}"
        );
        assert!(!damaged_output.exists());
    }

    let truncated = scratch.path().join("truncated.mcap");
    truncate_file(&source, &truncated)?;
    let truncated_error = assert_failure(&inspect(&truncated)?, "truncated MCAP inspect");
    assert!(
        truncated_error.contains("truncated") || truncated_error.contains("EOF"),
        "unexpected truncation error: {truncated_error}"
    );
    let truncated_output = scratch.path().join("truncated-export");
    assert_failure(
        &export(&truncated, &truncated_output)?,
        "truncated MCAP export",
    );
    assert!(
        !truncated_output.exists(),
        "truncated export left a partial destination"
    );

    let existing = scratch.path().join("existing-output");
    fs::create_dir(&existing).context("create protected output directory")?;
    fs::write(existing.join("sentinel"), b"keep these bytes")
        .context("write protected sentinel")?;
    let existing_error = assert_failure(&export(&source, &existing)?, "existing output rejection");
    assert!(existing_error.contains("exclusively create"));
    assert_eq!(
        fs::read(existing.join("sentinel")).context("read protected sentinel")?,
        b"keep these bytes"
    );
    assert_eq!(
        source_sha256(&source)?,
        source_before,
        "validation failures changed good input"
    );
    println!(
        "invalid_inputs=corrupt_crc,truncated existing_output_preserved={}",
        existing.display()
    );
    Ok(())
}

#[test]
fn native_lvdt_recording_inspects_and_exports_host_monotonic_samples() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("lvdt-inspect-export")?;
    let input = scratch.path().join("lvdt.mcap");
    let mut recorder = NativeRecorder::start(&input, &device(), Some(&native_configuration()))
        .context("start LVDT recorder")?;
    let events = vec![NativeEvent {
        t_us: 1_000_000,
        x: 1,
        y: 1,
        on: true,
    }];
    recorder
        .submit(std::sync::Arc::new(NativeBatch {
            events: events.clone(),
            triggers: Vec::new(),
            sensor_clock_us: 1_000_000,
            received_at: std::time::Instant::now(),
            health: None,
        }))
        .context("submit event batch")?;
    recorder
        .submit_lvdt(std::sync::Arc::new(LvdtBatch {
            channel: LvdtChannel::Two,
            samples: vec![
                LvdtSample {
                    host_mono_ns: 9_000_000_000,
                    voltage_v: -0.25,
                },
                LvdtSample {
                    host_mono_ns: 9_000_100_000,
                    voltage_v: 0.5,
                },
            ],
        }))
        .context("submit LVDT batch")?;
    let receipt = recorder.finish().context("finish LVDT recording")?;
    assert_eq!(receipt.lvdt_samples_written, 2);

    let inspected = inspect(&input)?;
    assert_success(&inspected, "LVDT MCAP inspect");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(
        inspect_json.contains(
            "\"lvdt_samples\": {\"count\": \"2\", \"channel\": \"CH2\", \"time_domain\": \"host_monotonic_ns\", \"time_unit\": \"nanoseconds\""
        ),
        "{inspect_json}"
    );
    assert!(
        inspect_json.contains(
            "\"host_monotonic_min_ns\": \"9000000000\", \"host_monotonic_max_ns\": \"9000100000\""
        ),
        "{inspect_json}"
    );

    let exported = scratch.path().join("lvdt-export");
    let export_result = export(&input, &exported)?;
    assert_success(&export_result, "LVDT MCAP export");
    verify_export_readback(&input, &exported, &events, &[], false)?;
    let export_metadata =
        fs::read_to_string(exported.join("metadata.json")).context("read LVDT export metadata")?;
    assert!(
        export_metadata.contains(
            "\"lvdt_samples\": {\"count\": \"2\", \"channel\": \"CH2\", \"time_domain\": \"host_monotonic_ns\""
        ),
        "{export_metadata}"
    );
    Ok(())
}

#[test]
fn larger_native_recording_is_exported_and_compared_in_full_with_mmap() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("large")?;
    let input = scratch.path().join("million-events.mcap");
    let event_count = 1_000_000usize;
    let trigger_count = 1_000usize;
    let base_us = (1u64 << 63) + 4_000_000;
    let mut recorder = NativeRecorder::start(&input, &device(), Some(&native_configuration()))
        .context("start bounded large native recorder")?;
    for batch_index in 0..5usize {
        let first = batch_index * 200_000;
        let last = first + 200_000;
        let events = (first..last)
            .map(|index| NativeEvent {
                t_us: base_us + index as u64,
                x: (index % u16::MAX as usize) as u16,
                y: ((index * 7) % u16::MAX as usize) as u16,
                on: index % 2 == 0,
            })
            .collect::<Vec<_>>();
        let triggers = (first / 1_000..last / 1_000)
            .map(|index| NativeTrigger {
                t_us: base_us + (index * 1_000 + 500) as u64,
                id: (index % 256) as u8,
                rising: index % 2 == 0,
            })
            .collect::<Vec<_>>();
        recorder
            .submit(std::sync::Arc::new(batch(events, triggers)))
            .context("submit within native recorder byte budget")?;
    }
    let receipt = recorder
        .finish()
        .context("finalize large native recording")?;
    assert_eq!(receipt.events_written, event_count as u64);
    assert_eq!(receipt.triggers_written, trigger_count as u64);
    let before = source_sha256(&input)?;
    assert_success(&inspect(&input)?, "large MCAP inspect");
    let output = scratch.path().join("million-events-export");
    assert_success(&export(&input, &output)?, "large MCAP export");
    let event_data = npy_payload(
        &output.join("events.npy"),
        &["'t'", "'x'", "'y'", "'on'", "'<u8'", "'<u2'", "'|b1'"],
        13,
    )?;
    assert_eq!(event_data.len() / 13, event_count);
    for (index, record) in event_data.as_chunks::<13>().0.iter().enumerate() {
        let [t0, t1, t2, t3, t4, t5, t6, t7, x0, x1, y0, y1, on] = *record;
        let observed = (
            u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            u16::from_le_bytes([x0, x1]),
            u16::from_le_bytes([y0, y1]),
            on != 0,
        );
        let expected = (
            base_us + index as u64,
            (index % u16::MAX as usize) as u16,
            ((index * 7) % u16::MAX as usize) as u16,
            index % 2 == 0,
        );
        assert_eq!(observed, expected, "large event {index}");
    }
    let trigger_data = npy_payload(
        &output.join("triggers.npy"),
        &["'t'", "'ids'", "'rising'", "'|u1'", "'|b1'"],
        10,
    )?;
    assert_eq!(trigger_data.len() / 10, trigger_count);
    for (index, record) in trigger_data.as_chunks::<10>().0.iter().enumerate() {
        let [t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = *record;
        let observed = (
            u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            id,
            rising != 0,
        );
        let expected = (
            base_us + (index * 1_000 + 500) as u64,
            (index % 256) as u8,
            index % 2 == 0,
        );
        assert_eq!(observed, expected, "large trigger {index}");
    }
    let metadata =
        fs::read_to_string(output.join("metadata.json")).context("read large export metadata")?;
    assert!(metadata.contains(&format!(
        "\"events\": {{\"file\": \"events.npy\", \"dtype\": [\"t:<u8\", \"x:<u2\", \"y:<u2\", \"on:bool\"], \"count\": \"{event_count}\""
    )));
    assert!(metadata.contains(&format!(
        "\"triggers\": {{\"file\": \"triggers.npy\", \"dtype\": [\"t:<u8\", \"ids:u1\", \"rising:bool\"], \"count\": \"{trigger_count}\""
    )));
    let source = fs::read(&input).context("read large exported source")?;
    assert!(
        mcap::MessageStream::new(&source)
            .context("open large exported source")?
            .count()
            >= 10
    );
    let output_bytes = fs::metadata(output.join("events.npy"))
        .context("stat exported events NPY")?
        .len()
        + fs::metadata(output.join("triggers.npy"))
            .context("stat exported triggers NPY")?
            .len();
    println!(
        "export_full_readback={} events={event_count} triggers={trigger_count} input_bytes={} output_bytes={}",
        output.display(),
        source.len(),
        output_bytes
    );
    assert_eq!(
        source_sha256(&input)?,
        before,
        "large export changed input digest"
    );
    println!(
        "cli_large_export={} events={event_count} triggers={trigger_count} source_sha256={before}",
        output.display()
    );
    Ok(())
}

#[test]
fn native_analysis_soft_watermark_omits_dense_spatial_frames_without_losing_temporal_data()
-> anyhow::Result<()> {
    assert_native_analysis_soft_watermark("dense-spatial-watermark", 2_000_000, 9, 1)
}

#[test]
fn native_analysis_soft_watermark_counts_off_cadence_terminal_frame() -> anyhow::Result<()> {
    assert_native_analysis_soft_watermark("terminal-spatial-watermark", 1_900_000, 9, 1)
}

#[test]
fn native_analysis_soft_watermark_counts_scheduled_and_terminal_frames() -> anyhow::Result<()> {
    assert_native_analysis_soft_watermark("scheduled-terminal-spatial-watermark", 2_100_000, 10, 2)
}

fn assert_native_analysis_soft_watermark(
    fixture_name: &str,
    final_offset_us: u64,
    planned_frames: u64,
    omitted_frames: u64,
) -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new(fixture_name)?;
    let source = scratch.path().join("dense-native-recorder.mcap");
    let output = scratch.path().join("dense-analysis.rrd");
    let base_us = (1_u64 << 63) + 123_000_000;
    let mut events = Vec::with_capacity(9 * 512);
    for frame in 0..=8_u64 {
        let offset_us = if frame == 8 {
            final_offset_us
        } else {
            frame * 250_000
        };
        let timestamp_us = base_us + offset_us;
        for index in 0..256_u32 {
            let x = (index % 16) as u16;
            let y = (index / 16) as u16;
            events.push(NativeEvent {
                t_us: timestamp_us,
                x,
                y,
                on: true,
            });
            events.push(NativeEvent {
                t_us: timestamp_us,
                x,
                y,
                on: false,
            });
        }
    }
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 125_000,
            id: 9,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 1_875_000,
            id: 9,
            rising: false,
        },
    ];
    record_native_with_geometry(&source, analysis_device(16, 16), events, triggers)?;
    let source_before = source_sha256(&source)?;
    let result = analyze_cli(
        &source,
        &output,
        &[
            "--window-us".as_ref(),
            "10000".as_ref(),
            "--spatial-soft-budget-bytes".as_ref(),
            "1".as_ref(),
            "--no-xy-time".as_ref(),
        ],
    )?;
    assert_success(&result, "dense native MCAP soft-watermark analysis");
    let summary = String::from_utf8_lossy(&result.stdout);
    let expected_frames = format!("spatial_frames=8/{planned_frames}");
    let expected_omitted = format!("spatial_omitted={omitted_frames}");
    for expected in [
        "4608 events, 2 triggers",
        expected_frames.as_str(),
        expected_omitted.as_str(),
        "spatial_points=64 (1 per polarity/view/frame)",
        "soft_cutoff=spatial soft watermark reached",
    ] {
        assert!(
            summary.contains(expected),
            "missing {expected:?}: {summary}"
        );
    }
    let output_bytes = fs::metadata(&output)
        .context("stat finalized dense analysis RRD")?
        .len();
    assert!(output_bytes > 0);
    assert!(
        output_bytes <= 256 * 1024 * 1024,
        "RRD is {output_bytes} bytes"
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "finalized dense analysis retained its incomplete marker"
    );

    let verified = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?;
    assert_success(
        &verified,
        "Rerun verification of dense soft-watermark output",
    );
    let on_counts = rerun_entity_text(&output, "events/window/on_events")?;
    let off_counts = rerun_entity_text(&output, "events/window/off_events")?;
    let total_rates = rerun_entity_text(&output, "events/temporal/rates/total_hz")?;
    let on_rates = rerun_entity_text(&output, "events/temporal/rates/on_hz")?;
    let off_rates = rerun_entity_text(&output, "events/temporal/rates/off_hz")?;
    for (name, values) in [
        ("exact ON temporal window count", on_counts.as_str()),
        ("exact OFF temporal window count", off_counts.as_str()),
    ] {
        assert!(values.contains("256.0"), "{name}: {values}");
    }
    for (name, values) in [
        ("exact total temporal rate", total_rates.as_str()),
        ("exact ON temporal rate", on_rates.as_str()),
        ("exact OFF temporal rate", off_rates.as_str()),
    ] {
        let expected = match name {
            "exact total temporal rate" => "51200.0",
            _ => "25600.0",
        };
        assert!(values.contains(expected), "{name}={expected}: {values}");
    }
    let dense_activity = rerun_entity_text(&output, "events/age/state")?;
    assert!(
        dense_activity.contains("active ON/OFF cells=256/256"),
        "{dense_activity}"
    );
    let spatial_status = rerun_entity_text(&output, "analysis/spatial/status")?;
    let expected_plan = format!("planned_frames_max={planned_frames}");
    let expected_watermark_omissions = format!("frames_omitted_by_soft_watermark={omitted_frames}");
    for expected in [
        expected_plan.as_str(),
        "frames_logged=8",
        expected_watermark_omissions.as_str(),
        "soft_watermark_bytes=1",
        "spatial points are deterministic samples, not complete event data",
    ] {
        assert!(
            spatial_status.contains(expected),
            "missing {expected:?}: {spatial_status}"
        );
    }
    let cutoff = rerun_entity_text(&output, "analysis/spatial/cutoff")?;
    assert!(cutoff.contains("after 8 sampled frames"), "{cutoff}");
    assert!(
        cutoff.contains(&format!("{omitted_frames} planned spatial frames omitted")),
        "{cutoff}"
    );

    let inspected = inspect(&source)?;
    assert_success(
        &inspected,
        "read back unchanged primary MCAP after analysis",
    );
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(
        inspect_json.contains("\"count\": \"4608\""),
        "{inspect_json}"
    );
    assert!(inspect_json.contains("\"count\": \"2\""), "{inspect_json}");
    assert_eq!(source_sha256(&source)?, source_before);
    println!(
        "dense_spatial_watermark_rrd={} bytes={} exact_temporal_counts=verified spatial_frames=8/{planned_frames} omitted={omitted_frames} source_sha256={source_before}",
        output.display(),
        output_bytes
    );
    Ok(())
}
