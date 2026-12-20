use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::AtomicBool,
    time::Instant,
};

use anyhow::{Context, anyhow};
use mcap::{Attachment, Summary};
use native_raw_evt3::{
    AttachmentKind, ContainerVersion, Evt3InitialState, HostClockContract, HostReceipt,
    ManifestEntry, RawEvt3Attachment, RawEvt3Error, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Spec,
    RawEvt3Writer, RecoveredRecording, RecoveryIssue, RecoveryOutcome, SensorClockStartMicros,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};
use native_recording::NativeRecorder;
use native_replay::NativeReplayReader;
use native_stream_types::clock::{ClockAlignment, ClockAlignmentStatus, ClockAnchor};
use native_stream_types::{
    LvdtBatch, LvdtChannel, LvdtSample, NativeBatch, NativeDeviceInfo, NativeEvent,
    NativeRecordingConfiguration, NativeTrigger, PiezoBatch, PiezoSample, decode_lvdt_batch,
    decode_piezo_batch, encode_lvdt_batch, encode_piezo_batch,
};
use prophesee_events::{
    provenance::CompletionClassification,
    raw_evt3::{
        CheckpointError, CheckpointSidecarError, DerivationError, DerivationOptions, Evt3Decoder,
        RawEvt3ReadError, RawEvt3Recording, RawSeekError, checkpoint_sidecar_path,
        derivation_cache_fingerprint, derive_raw_evt3_container,
        derive_raw_evt3_container_with_piezo, derive_raw_evt3_container_with_spools,
        read_checkpoint_sidecar, seek_evt3_tail, seek_raw_evt3_tail, sequential_tail_digest,
    },
};
use sha2::{Digest, Sha256};

const CREATED_NS: u64 = 1_700_000_000_000_000_000;

fn expect_err<T, E>(result: Result<T, E>, context: &str) -> anyhow::Result<E> {
    match result {
        Ok(_) => Err(anyhow!("{context}: expected error")),
        Err(error) => Ok(error),
    }
}

fn device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-raw-evt3-fixture".into(),
        serial: "raw-evt3-test".into(),
        width: 32,
        height: 24,
    }
}

fn assert_incomplete_evidence(error: &DerivationError) -> anyhow::Result<()> {
    let issue = match error {
        DerivationError::Source(RawEvt3ReadError::Incomplete { source }) => source,
        DerivationError::Raw(RawEvt3Error::Incomplete(issue)) => issue,
        _ => return Err(anyhow!("expected incomplete raw evidence, got {error}")),
    };
    assert!(
        !issue.to_string().is_empty(),
        "incomplete recovery issue must describe the refusal"
    );
    let mut source = std::error::Error::source(error);
    let mut preserved = false;
    while let Some(error) = source {
        if error.downcast_ref::<RecoveryIssue>().is_some() {
            preserved = true;
            break;
        }
        source = error.source();
    }
    assert!(
        preserved,
        "incomplete recovery issue is preserved as the error source"
    );
    Ok(())
}

fn configuration() -> NativeRecordingConfiguration {
    NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![
            ("source_kind".into(), "synthetic".into()),
            ("fixture_label".into(), "raw evt3 derivation".into()),
            ("configuration_state_status".into(), "unavailable".into()),
            ("configuration_state_sha256".into(), "unavailable".into()),
            (
                "configuration_state_missing_reason".into(),
                "not_available_at_recording_start".into(),
            ),
            (
                "configuration_acknowledged_application_status".into(),
                "unavailable".into(),
            ),
            ("device_capabilities_status".into(), "unavailable".into()),
            ("device_capabilities_sha256".into(), "unavailable".into()),
            (
                "device_capabilities_missing_reason".into(),
                "not_available_at_recording_start".into(),
            ),
        ],
    }
}

fn snapshot_configuration(
    state_packet: &[u8],
    capabilities_packet: &[u8],
) -> NativeRecordingConfiguration {
    NativeRecordingConfiguration {
        attachments: vec![
            (
                "configuration-state.pcapmsg".into(),
                "application/x-flatbuffers".into(),
                state_packet.to_vec(),
            ),
            (
                "device-capabilities.pcapmsg".into(),
                "application/x-flatbuffers".into(),
                capabilities_packet.to_vec(),
            ),
        ],
        metadata: vec![
            ("source_kind".into(), "synthetic".into()),
            ("fixture_label".into(), "raw evt3 derivation".into()),
            ("configuration_state_status".into(), "available".into()),
            (
                "configuration_state_sha256".into(),
                snapshot_sha256(state_packet),
            ),
            (
                "configuration_state_missing_reason".into(),
                "not_applicable".into(),
            ),
            (
                "configuration_acknowledged_application_status".into(),
                "available".into(),
            ),
            ("device_capabilities_status".into(), "available".into()),
            (
                "device_capabilities_sha256".into(),
                snapshot_sha256(capabilities_packet),
            ),
            (
                "device_capabilities_missing_reason".into(),
                "not_applicable".into(),
            ),
        ],
    }
}

fn snapshot_sha256(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn configuration_state_packet() -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let state = prophesee_events::wire::ConfigurationState::create(
        &mut builder,
        &prophesee_events::wire::ConfigurationStateArgs {
            session_generation: 11,
            request_id: 23,
            acknowledged_request_id: 23,
            ..Default::default()
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version: 1,
            payload_type: prophesee_events::wire::Payload::ConfigurationState,
            payload: Some(state.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn device_capabilities_packet() -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let driver_name = builder.create_string("prophesee");
    let driver_version = builder.create_string("0.17.0");
    let capabilities = prophesee_events::wire::DeviceCapabilities::create(
        &mut builder,
        &prophesee_events::wire::DeviceCapabilitiesArgs {
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: device().width as u16,
            height: device().height as u16,
            ..Default::default()
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version: 1,
            payload_type: prophesee_events::wire::Payload::DeviceCapabilities,
            payload: Some(capabilities.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn batch(
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    sensor_clock_us: u64,
) -> NativeBatch {
    NativeBatch {
        events,
        triggers,
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }
}

fn fixture_batches() -> Vec<NativeBatch> {
    let second_base = u64::from(u32::MAX) + 103;
    let second_far = second_base + u64::from(u32::MAX) + 1;
    vec![
        batch(
            vec![
                NativeEvent {
                    t_us: 100,
                    x: 2,
                    y: 3,
                    on: true,
                },
                NativeEvent {
                    t_us: 120,
                    x: 5,
                    y: 8,
                    on: false,
                },
                NativeEvent {
                    t_us: 130,
                    x: 31,
                    y: 23,
                    on: true,
                },
            ],
            vec![
                NativeTrigger {
                    t_us: 110,
                    id: 3,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 129,
                    id: 4,
                    rising: false,
                },
            ],
            130,
        ),
        batch(
            vec![
                NativeEvent {
                    t_us: second_base,
                    x: 9,
                    y: 10,
                    on: false,
                },
                NativeEvent {
                    t_us: second_base + 1,
                    x: 11,
                    y: 12,
                    on: true,
                },
                NativeEvent {
                    t_us: second_far,
                    x: 13,
                    y: 14,
                    on: false,
                },
            ],
            vec![
                NativeTrigger {
                    t_us: second_base + 2,
                    id: 7,
                    rising: true,
                },
                NativeTrigger {
                    t_us: second_far + 1,
                    id: 8,
                    rising: false,
                },
            ],
            second_far + 1,
        ),
    ]
}

fn write_native_fixture(path: &Path) -> anyhow::Result<()> {
    write_native_fixture_with_configuration(path, &configuration())
}

fn write_native_fixture_with_configuration(
    path: &Path,
    configuration: &NativeRecordingConfiguration,
) -> anyhow::Result<()> {
    let mut recorder = NativeRecorder::start(path, &device(), Some(configuration))
        .context("start native writer")?;
    for batch in fixture_batches() {
        recorder
            .submit(std::sync::Arc::new(batch))
            .context("admit native batch")?;
    }
    recorder.finish().context("finish native writer")?;
    Ok(())
}

fn read_metadata(bytes: &[u8]) -> anyhow::Result<BTreeMap<String, BTreeMap<String, String>>> {
    let summary = Summary::read(bytes)
        .context("read MCAP summary")?
        .context("MCAP summary")?;
    let mut metadata = BTreeMap::new();
    for index in &summary.metadata_indexes {
        let record = mcap::read::metadata(bytes, index).context("read metadata")?;
        metadata.insert(record.name, record.metadata);
    }
    Ok(metadata)
}

fn read_attachments(bytes: &[u8]) -> anyhow::Result<BTreeMap<String, Attachment<'static>>> {
    let summary = Summary::read(bytes)
        .context("read MCAP summary")?
        .context("MCAP summary")?;
    let mut attachments = BTreeMap::new();
    for index in &summary.attachment_indexes {
        let attachment = mcap::read::attachment(bytes, index).context("read attachment")?;
        attachments.insert(
            attachment.name.clone(),
            Attachment {
                log_time: attachment.log_time,
                create_time: attachment.create_time,
                name: attachment.name,
                media_type: attachment.media_type,
                data: std::borrow::Cow::Owned(attachment.data.into_owned()),
            },
        );
    }
    Ok(attachments)
}

fn topics(bytes: &[u8]) -> anyhow::Result<BTreeMap<String, Vec<Vec<u8>>>> {
    let mut messages: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    for message in mcap::MessageStream::new(bytes).context("open derived MCAP messages")? {
        let message = message.context("read derived MCAP message")?;
        messages
            .entry(message.channel.topic.clone())
            .or_default()
            .push(message.data.to_vec());
    }
    Ok(messages)
}

struct Evt3Encoder {
    words: Vec<u16>,
    current_t: u64,
    overflows: u32,
    previous_msb_t: u16,
    previous_lsb_t: u16,
}

impl Evt3Encoder {
    fn new() -> Self {
        Self {
            words: Vec::new(),
            current_t: 0,
            overflows: 0,
            previous_msb_t: 0,
            previous_lsb_t: 0,
        }
    }

    fn set_time(&mut self, target: u64) {
        assert!(target >= self.current_t);
        while u64::from(self.overflows) < (target >> 24) {
            self.advance_msb(0x0fff);
            self.push_word(0x8000);
            self.overflows += 1;
            self.previous_msb_t = 0;
            self.previous_lsb_t = 0;
        }
        let target_msb = ((target >> 12) & 0x0fff) as u16;
        let target_lsb = (target & 0x0fff) as u16;
        self.advance_msb(target_msb);
        if target_lsb != self.previous_lsb_t {
            self.push_word(0x6000 | target_lsb);
            self.previous_lsb_t = target_lsb;
        }
        self.current_t = target;
    }

    fn advance_msb(&mut self, target: u16) {
        while self.previous_msb_t != target {
            let delta = i32::from(target) - i32::from(self.previous_msb_t);
            let next = if delta > 2047 {
                self.previous_msb_t.wrapping_add(1024)
            } else {
                target
            };
            self.push_word(0x8000 | next);
            self.previous_msb_t = next;
            self.previous_lsb_t = 0;
        }
    }

    fn push_word(&mut self, word: u16) {
        self.words.push(word);
    }

    fn push_event(&mut self, event: NativeEvent) {
        self.set_time(event.t_us);
        self.push_word(event.y & 0x07ff);
        self.push_word(0x2000 | (u16::from(event.on) << 11) | (event.x & 0x07ff));
    }

    fn push_trigger(&mut self, trigger: NativeTrigger) {
        self.set_time(trigger.t_us);
        self.push_word(0xa000 | (u16::from(trigger.id) << 8) | u16::from(trigger.rising));
    }
}

fn encode_batch(encoder: &mut Evt3Encoder, batch: &NativeBatch) -> anyhow::Result<Vec<u8>> {
    let start = encoder.words.len();
    let mut items = Vec::new();
    for (index, event) in batch.events.iter().enumerate() {
        items.push((event.t_us, 0_u8, index, *event, None));
    }
    for (index, trigger) in batch.triggers.iter().enumerate() {
        items.push((
            trigger.t_us,
            1_u8,
            index,
            NativeEvent {
                t_us: 0,
                x: 0,
                y: 0,
                on: false,
            },
            Some(*trigger),
        ));
    }
    items.sort_by_key(|(t_us, kind, index, _, _)| (*t_us, *kind, *index));
    for (_, _, _, event, trigger) in items {
        if let Some(trigger) = trigger {
            encoder.push_trigger(trigger);
        } else {
            encoder.push_event(event);
        }
    }
    let words = encoder
        .words
        .get(start..)
        .context("encoded EVT3 batch word range")?;
    Ok(words.iter().flat_map(|word| word.to_le_bytes()).collect())
}

type ManifestMetadata = BTreeMap<String, BTreeMap<String, String>>;
type ManifestEntries = (Vec<ManifestEntry>, ManifestMetadata);

fn manifest_entries(native_path: &Path) -> anyhow::Result<ManifestEntries> {
    let native_bytes = fs::read(native_path).context("read native fixture")?;
    let metadata = read_metadata(&native_bytes)?;
    let mut entries = Vec::new();
    for name in ["bench", "recording_configuration", "recording_context"] {
        let fields = metadata
            .get(name)
            .with_context(|| format!("native fixture metadata record {name}"))?;
        for (key, value) in fields {
            let value = if value.is_empty() {
                "\0".to_owned()
            } else {
                value.clone()
            };
            entries.push(ManifestEntry::new(format!("{name}.{key}"), value));
        }
    }
    Ok((entries, metadata))
}

fn write_raw_fixture(path: &Path, native_path: &Path) -> anyhow::Result<()> {
    write_raw_fixture_with_attachments(path, native_path, Vec::new())
}

fn write_raw_fixture_with_attachments(
    path: &Path,
    native_path: &Path,
    attachments: Vec<RawEvt3Attachment>,
) -> anyhow::Result<()> {
    write_raw_fixture_version(path, native_path, attachments, ContainerVersion::CURRENT)
}

fn write_raw_fixture_version(
    path: &Path,
    native_path: &Path,
    attachments: Vec<RawEvt3Attachment>,
    version: ContainerVersion,
) -> anyhow::Result<()> {
    write_raw_container(
        path,
        native_path,
        [0xab; 16],
        attachments,
        version,
        &fixture_batches(),
    )
}

fn write_raw_fixture_with_session(
    path: &Path,
    native_path: &Path,
    session_id: [u8; 16],
    batches: &[NativeBatch],
) -> anyhow::Result<()> {
    write_raw_container(
        path,
        native_path,
        session_id,
        Vec::new(),
        ContainerVersion::CURRENT,
        batches,
    )
}

fn write_raw_container(
    path: &Path,
    native_path: &Path,
    session_id: [u8; 16],
    attachments: Vec<RawEvt3Attachment>,
    version: ContainerVersion,
    batches: &[NativeBatch],
) -> anyhow::Result<()> {
    write_raw_container_with_contract(
        path,
        native_path,
        session_id,
        attachments,
        version,
        batches,
        None,
    )
}

fn write_raw_container_with_contract(
    path: &Path,
    native_path: &Path,
    session_id: [u8; 16],
    attachments: Vec<RawEvt3Attachment>,
    version: ContainerVersion,
    batches: &[NativeBatch],
    host_clock_contract: Option<HostClockContract>,
) -> anyhow::Result<()> {
    let (entries, _) = manifest_entries(native_path)?;
    let spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            device().name,
            device().serial,
        )
        .context("raw EVT3 source identity")?,
        SensorGeometry::new(device().width, device().height).context("raw EVT3 sensor geometry")?,
        CREATED_NS,
        session_id,
    )
    .with_host_clock_contract(host_clock_contract)
    .with_manifest_entries(entries)
    .with_attachments(attachments)
    .with_container_version(version);
    let writer = RawEvt3Writer::create(
        path,
        spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?,
    )
    .context("create raw EVT3 writer")?;
    let mut encoder = Evt3Encoder::new();
    for (index, batch) in batches.iter().enumerate() {
        let payload = encode_batch(&mut encoder, batch)?;
        writer
            .admit_block(
                HostReceipt {
                    unix_ns: CREATED_NS + (index as u64 + 1) * 1_000_000,
                    monotonic_ns: (index as u64 + 1) * 1_000_000,
                },
                &payload,
            )
            .context("admit raw EVT3 block")?;
    }
    let receipt = writer.finish();
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    Ok(())
}

fn read_replay(path: &Path) -> anyhow::Result<(Vec<NativeEvent>, Vec<NativeTrigger>)> {
    let mut reader = NativeReplayReader::open(path).context("open replay source")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    };
    while reader
        .read_batch_into(&mut batch)
        .context("read replay batch")?
    {
        events.extend(batch.events.iter().copied());
        triggers.extend(batch.triggers.iter().copied());
    }
    Ok((events, triggers))
}

#[test]
fn offline_derivation_matches_native_writer_and_existing_readers() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-fixture.mcap");
    let container_path = directory.path().join("raw-fixture.evt3");
    let derived_path = directory.path().join("derived-fixture.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;

    let report = derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive event MCAP")?;

    assert_eq!(report.output, derived_path);
    assert_eq!(report.container_name, "raw-evt3-evidence-v2");
    assert_eq!(report.container_version, 2);
    assert_eq!(report.attachment_count, 0);
    assert!(report.reproduced_attachments.is_empty());
    assert_eq!(
        report.unavailable_attachments,
        vec![
            "configuration-state.pcapmsg".to_owned(),
            "device-capabilities.pcapmsg".to_owned()
        ]
    );
    assert_eq!(report.source_kind, "synthetic");
    assert_eq!(report.source_model, "unknown");
    assert_eq!(report.source_name, device().name);
    assert_eq!(report.source_serial, device().serial);
    assert_eq!(report.event_count, 6);
    assert_eq!(report.trigger_count, 4);
    assert_eq!(report.first_event_us, Some(100));
    assert_eq!(report.last_event_us, Some(u64::from(u32::MAX) * 2 + 104));
    assert_eq!(report.first_trigger_us, Some(110));
    assert_eq!(report.last_trigger_us, Some(u64::from(u32::MAX) * 2 + 105));
    assert_eq!(report.block_count, 2);
    assert_eq!(report.checkpoint_index.len(), 2);
    assert_eq!(report.resynchronisations, 0);
    assert_eq!(report.suppressed_events, 0);
    assert_eq!(report.first_receipt_unix_ns, Some(CREATED_NS + 1_000_000));
    assert_eq!(report.last_receipt_unix_ns, Some(CREATED_NS + 2_000_000));
    assert!(report.capture_elapsed_seconds >= 0.0);
    assert!(report.output_bytes > 0);
    assert!(!PathBuf::from(format!("{}.incomplete", derived_path.display())).exists());

    let native_bytes = fs::read(&native_path).context("read native MCAP")?;
    let derived_bytes = fs::read(&derived_path).context("read derived MCAP")?;
    let native_topics = topics(&native_bytes)?;
    let derived_topics = topics(&derived_bytes)?;
    for topic in ["/events", "/triggers", "/dsp/rates"] {
        assert_eq!(
            derived_topics.get(topic),
            native_topics.get(topic),
            "derived payloads differ on {topic}"
        );
    }
    assert_eq!(
        derived_topics.get("/dsp/frames"),
        native_topics.get("/dsp/frames")
    );

    let native_metadata = read_metadata(&native_bytes)?;
    let derived_metadata = read_metadata(&derived_bytes)?;
    for name in [
        "bench",
        "recording_configuration",
        "recording_context",
        "run_stats",
    ] {
        assert_eq!(
            derived_metadata.get(name),
            native_metadata.get(name),
            "derived metadata differs on {name}"
        );
    }
    let derivation = derived_metadata
        .get("raw_derivation")
        .context("derived provenance metadata")?;
    assert_eq!(
        derivation
            .get("container_name")
            .context("container_name")?
            .as_str(),
        "raw-evt3-evidence-v2"
    );
    assert_eq!(
        derivation
            .get("container_version")
            .context("container_version")?
            .as_str(),
        "2"
    );
    assert_eq!(
        derivation
            .get("primary_artifact")
            .context("primary_artifact")?
            .as_str(),
        "raw_evt3_evidence_v2"
    );
    assert_eq!(
        derivation
            .get("source_kind")
            .context("source_kind")?
            .as_str(),
        "synthetic"
    );
    assert_eq!(
        derivation
            .get("block_count")
            .context("block_count")?
            .as_str(),
        "2"
    );
    assert_eq!(
        derivation.get("session_id").context("session_id")?.as_str(),
        "abababababababababababababababab"
    );
    assert_eq!(
        derivation
            .get("derivation_version")
            .context("derivation_version")?
            .as_str(),
        "raw-evt3-to-mcap-v1"
    );
    assert_eq!(
        derivation
            .get("provenance_attachments")
            .context("provenance_attachments")?
            .as_str(),
        "absent_from_raw_evt3_evidence_v2"
    );
    assert_eq!(
        derivation
            .get("attachment_count")
            .context("attachment_count")?
            .as_str(),
        "0"
    );
    assert_eq!(
        derivation
            .get("reproduced_attachments")
            .context("reproduced_attachments")?
            .as_str(),
        ""
    );
    assert_eq!(
        derivation
            .get("unavailable_attachments")
            .context("unavailable_attachments")?
            .as_str(),
        "configuration-state.pcapmsg,device-capabilities.pcapmsg"
    );
    assert_eq!(
        derivation
            .get("provenance_declarations")
            .context("provenance_declarations")?
            .as_str(),
        "reconciled_from_container_attachments"
    );
    assert_eq!(
        derivation
            .get("device_attachment")
            .context("device_attachment")?
            .as_str(),
        "reconstructed_from_container_header"
    );
    let manifest_fields: usize = derived_metadata
        .iter()
        .filter(|(name, _)| name.starts_with("raw_manifest_"))
        .map(|(_, fields)| fields.len())
        .sum();
    assert_eq!(manifest_fields, report.manifest_entry_count);

    let native_attachments = read_attachments(&native_bytes)?;
    let derived_attachments = read_attachments(&derived_bytes)?;
    let name = "device.pcapmsg";
    let derived_device = derived_attachments
        .get(name)
        .with_context(|| format!("derived attachment {name}"))?;
    let native_device = native_attachments
        .get(name)
        .with_context(|| format!("native attachment {name}"))?;
    assert_eq!(derived_device.media_type, native_device.media_type);
    assert_eq!(
        derived_device.data, native_device.data,
        "synthesized device attachment differs from the native writer"
    );

    let native_summary = Summary::read(&native_bytes)
        .context("read native summary")?
        .context("native summary")?;
    let derived_summary = Summary::read(&derived_bytes)
        .context("read derived summary")?
        .context("derived summary")?;
    for (topic, expected) in [
        ("/events", "speckle.events.v1"),
        ("/triggers", "speckle.triggers.v1"),
        ("/dsp/rates", "speckle.rates.v1"),
        ("/dsp/frames", "speckle.frames.v1"),
    ] {
        let native_channel = native_summary
            .channels
            .values()
            .find(|channel| channel.topic == topic)
            .context("native channel")?;
        let derived_channel = derived_summary
            .channels
            .values()
            .find(|channel| channel.topic == topic)
            .context("derived channel")?;
        assert_eq!(
            native_channel.message_encoding,
            derived_channel.message_encoding
        );
        let native_schema = native_channel.schema.as_ref().context("native schema")?;
        let derived_schema = derived_channel.schema.as_ref().context("derived schema")?;
        assert_eq!(native_schema.name, derived_schema.name);
        assert_eq!(native_schema.encoding, derived_schema.encoding);
        assert_eq!(native_schema.data, derived_schema.data);
        assert_eq!(native_schema.name, expected);
    }

    let (native_events, native_triggers) = read_replay(&native_path)?;
    let (derived_events, derived_triggers) = read_replay(&derived_path)?;
    assert_eq!(derived_events, native_events);
    assert_eq!(derived_triggers, native_triggers);
    assert_eq!(derived_events.len(), 6);
    assert_eq!(derived_triggers.len(), 4);

    let native_inspection =
        prophesee_events::provenance::inspect(&native_path, &AtomicBool::new(false))
            .context("inspect native fixture")?;
    let derived_inspection =
        prophesee_events::provenance::inspect(&derived_path, &AtomicBool::new(false))
            .context("inspect derived fixture")?;
    assert_eq!(derived_inspection.event_count, 6);
    assert_eq!(derived_inspection.trigger_count, 4);
    assert_eq!(
        derived_inspection.completion,
        CompletionClassification::Verified
    );
    assert!(
        derived_inspection
            .completion_description
            .contains("declared_events=6"),
        "{}",
        derived_inspection.completion_description
    );
    assert_eq!(
        derived_inspection.recording_context,
        native_inspection.recording_context
    );
    assert_eq!(
        derived_inspection.configuration_metadata,
        native_inspection.configuration_metadata
    );
    assert_eq!(
        derived_inspection.bench_metadata,
        native_inspection.bench_metadata
    );

    let container_bytes = fs::read(&container_path).context("read raw container")?;
    let container_digest: [u8; 32] = Sha256::digest(&container_bytes).into();
    assert_eq!(report.container_sha256, hex_text(&container_digest));
    println!(
        "native_events={} native_triggers={} derived_events={} derived_triggers={} blocks={} payload_bytes={} checkpoints={} event_payloads_equal=true trigger_payloads_equal=true rate_payloads_equal=true schemas_equal=true metadata_equal=true device_attachment_equal=true replay_equal=true provenance_equal=true container_sha256={}",
        native_events.len(),
        native_triggers.len(),
        derived_events.len(),
        derived_triggers.len(),
        report.block_count,
        report.evt3_payload_bytes,
        report.checkpoint_index.len(),
        report.container_sha256
    );
    Ok(())
}

#[test]
fn derivation_cache_fingerprint_tracks_the_checkpoint_layout() {
    let default = derivation_cache_fingerprint(&DerivationOptions::default());
    let other = derivation_cache_fingerprint(&DerivationOptions {
        checkpoint_interval_blocks: 64,
    });
    assert_ne!(default, other);
    assert!(default.contains("raw-evt3-to-mcap-v1"));
    assert!(
        default.contains(
            &DerivationOptions::default()
                .checkpoint_interval_blocks
                .to_string()
        )
    );
}

#[test]
fn derivation_uses_manifest_evt3_state_for_packed_prefix_events() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let raw_path = directory.path().join("initial-state.evt3");
    let derived_path = directory.path().join("initial-state.mcap");
    let state = Evt3InitialState {
        sensor_time_us: 1_000,
        overflows: 0,
        previous_msb_t: 0,
        previous_lsb_t: 1_000,
        x: 10,
        y: 5,
        polarity_on: true,
    };
    let entries = manifest_entries_for_empty(&directory)?;
    let spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            device().name,
            device().serial,
        )
        .context("raw EVT3 source identity")?,
        SensorGeometry::new(device().width, device().height).context("raw EVT3 sensor geometry")?,
        CREATED_NS,
        [0xce; 16],
    )
    .with_manifest_entries(entries)
    .with_sensor_clock_start(SensorClockStartMicros::new(state.sensor_time_us))
    .with_evt3_initial_state(Some(state));
    let writer = RawEvt3Writer::create(
        &raw_path,
        spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?,
    )
    .context("create initial-state EVT3 writer")?;
    let payload: Vec<u8> = [0x4003u16]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    writer
        .admit_block(
            HostReceipt {
                unix_ns: CREATED_NS + 1_000,
                monotonic_ns: 1_000,
            },
            &payload,
        )
        .context("admit initial-state EVT3 block")?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let report = derive_raw_evt3_container(&raw_path, &derived_path, &DerivationOptions::default())
        .context("derive from captured EVT3 state")?;
    assert_eq!(report.sensor_clock_seed_source, "manifest");
    assert_eq!(report.sensor_clock_seed_us, Some(1_000));
    let (events, triggers) = read_replay(&derived_path)?;
    assert!(triggers.is_empty());
    assert_eq!(
        events,
        vec![
            NativeEvent {
                t_us: 1_000,
                x: 10,
                y: 5,
                on: true
            },
            NativeEvent {
                t_us: 1_000,
                x: 11,
                y: 5,
                on: true
            }
        ]
    );
    Ok(())
}

fn manifest_entries_for_empty(directory: &tempfile::TempDir) -> anyhow::Result<Vec<ManifestEntry>> {
    let native_path = directory.path().join("native-empty.mcap");
    write_native_fixture(&native_path)?;
    let (entries, _) = manifest_entries(&native_path)?;
    Ok(entries)
}

#[test]
fn derived_mcap_copies_piezo_spool_samples_and_rejects_truncated_records() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-fixture.mcap");
    write_native_fixture(&native_path)?;
    let raw_path = directory.path().join("with-piezo.evt3");
    write_raw_fixture(&raw_path, &native_path)?;
    let spool = directory.path().join("with-piezo.piezo.partial");
    let batch = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 500,
                raw: 1_000,
                host_mono_ns: 1_000_000,
            },
            PiezoSample {
                device_us: 1_500,
                raw: 1_100,
                host_mono_ns: 2_000_000,
            },
        ],
    };
    let encoded = encode_piezo_batch(&batch).context("encode piezo fixture batch")?;
    let mut spool_bytes = (encoded.len() as u32).to_le_bytes().to_vec();
    spool_bytes.extend_from_slice(&encoded);
    fs::write(&spool, &spool_bytes).context("write piezo fixture spool")?;
    let derived_path = directory.path().join("with-piezo.mcap");
    let report = derive_raw_evt3_container_with_piezo(
        &raw_path,
        &derived_path,
        &DerivationOptions::default(),
        Some(&spool),
    )
    .context("derive with piezo spool")?;
    assert_eq!(report.piezo_sample_count, 2);
    let derived_bytes = fs::read(&derived_path).context("read derived piezo MCAP")?;
    let messages = mcap::MessageStream::new(&derived_bytes)
        .context("open derived piezo MCAP messages")?
        .map(|message| message.context("read derived piezo MCAP message"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let piezo: Vec<_> = messages
        .iter()
        .filter(|message| message.channel.topic == "/piezo/samples")
        .collect();
    assert_eq!(piezo.len(), 1);
    let sample_message = piezo
        .first()
        .copied()
        .context("piezo sample topic message")?;
    assert_eq!(sample_message.data.as_ref(), encoded.as_slice());
    assert_eq!(
        decode_piezo_batch(sample_message.data.as_ref()).context("decode piezo samples")?,
        batch
    );

    let truncated_spool = directory.path().join("truncated.piezo.partial");
    fs::write(&truncated_spool, [1_u8, 2, 3]).context("write truncated piezo spool")?;
    let failed_path = directory.path().join("truncated.mcap");
    let error = expect_err(
        derive_raw_evt3_container_with_piezo(
            &raw_path,
            &failed_path,
            &DerivationOptions::default(),
            Some(&truncated_spool),
        ),
        "a truncated piezo header must be refused",
    )?;
    assert!(error.to_string().contains("ends inside a record header"));
    assert!(!failed_path.exists());
    Ok(())
}

#[test]
fn derived_mcap_copies_lvdt_spool_samples_with_shared_host_clock_contract()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-lvdt-fixture.mcap");
    write_native_fixture(&native_path)?;
    let raw_path = directory.path().join("with-lvdt.evt3");
    write_raw_container_with_contract(
        &raw_path,
        &native_path,
        [0xad; 16],
        Vec::new(),
        ContainerVersion::CURRENT,
        &fixture_batches(),
        Some(HostClockContract::SharedProcessHostMonotonicV1),
    )?;
    let first = LvdtBatch {
        channel: LvdtChannel::Two,
        samples: vec![
            LvdtSample {
                host_mono_ns: 1_000_000,
                voltage_v: -0.25,
            },
            LvdtSample {
                host_mono_ns: 1_500_000,
                voltage_v: 0.5,
            },
        ],
    };
    let second = LvdtBatch {
        channel: LvdtChannel::Two,
        samples: vec![LvdtSample {
            host_mono_ns: 2_000_000,
            voltage_v: 0.125,
        }],
    };
    let first_payload = encode_lvdt_batch(&first).context("encode first lvdt spool batch")?;
    let second_payload = encode_lvdt_batch(&second).context("encode second lvdt spool batch")?;
    let mut spool_bytes = (first_payload.len() as u32).to_le_bytes().to_vec();
    spool_bytes.extend_from_slice(&first_payload);
    spool_bytes.extend_from_slice(&(second_payload.len() as u32).to_le_bytes());
    spool_bytes.extend_from_slice(&second_payload);
    let spool = directory.path().join("with-lvdt.lvdt.partial");
    fs::write(&spool, &spool_bytes).context("write lvdt fixture spool")?;
    let derived_path = directory.path().join("with-lvdt.mcap");
    let report = derive_raw_evt3_container_with_spools(
        &raw_path,
        &derived_path,
        &DerivationOptions::default(),
        None,
        Some(&spool),
    )
    .context("derive with lvdt spool")?;
    assert_eq!(report.lvdt_sample_count, 3);
    let derived_bytes = fs::read(&derived_path).context("read derived lvdt MCAP")?;
    let metadata = read_metadata(&derived_bytes)?;
    let derivation = metadata
        .get("raw_derivation")
        .context("raw_derivation metadata")?;
    assert_eq!(
        derivation
            .get("lvdt_samples_written")
            .map(String::as_str),
        Some("3")
    );
    let summary = Summary::read(&derived_bytes)?
        .context("read derived lvdt MCAP summary")?;
    assert!(
        summary.schemas.values().any(|schema| {
            let schema_data: &[u8] = schema.data.as_ref();
            schema.name == native_stream_types::mcap_contract::LVDT_CHANNEL.schema_name
                && schema_data == native_stream_types::mcap_contract::LVDT_CHANNEL.schema
        }),
        "derived MCAP is missing the LVDT schema"
    );
    let lvdt_messages = mcap::MessageStream::new(&derived_bytes)
        .context("open derived lvdt messages")?
        .map(|message| message.context("read derived lvdt message"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let lvdt_batches = lvdt_messages
        .iter()
        .filter(|message| message.channel.topic == "/lvdt/samples")
        .map(|message| decode_lvdt_batch(message.data.as_ref()).context("decode derived lvdt batch"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(lvdt_batches, vec![first, second]);

    let legacy_raw_path = directory.path().join("with-lvdt-legacy.evt3");
    write_raw_container_with_contract(
        &legacy_raw_path,
        &native_path,
        [0xae; 16],
        Vec::new(),
        ContainerVersion::CURRENT,
        &fixture_batches(),
        None,
    )?;
    let legacy_output = directory.path().join("with-lvdt-legacy.mcap");
    let error = expect_err(
        derive_raw_evt3_container_with_spools(
            &legacy_raw_path,
            &legacy_output,
            &DerivationOptions::default(),
            None,
            Some(&spool),
        ),
        "legacy clock contract must reject an LVDT spool",
    )?;
    assert!(matches!(
        error,
        DerivationError::LvdtSpoolRequiresSharedHostClock
    ));
    assert!(!legacy_output.exists());
    assert!(!PathBuf::from(format!("{}.incomplete", legacy_output.display())).exists());
    assert!(!checkpoint_sidecar_path(&legacy_output).exists());

    let regressing = LvdtBatch {
        channel: LvdtChannel::Two,
        samples: vec![LvdtSample {
            host_mono_ns: 500_000,
            voltage_v: 0.25,
        }],
    };
    let regressing_payload = encode_lvdt_batch(&regressing).context("encode regressing lvdt")?;
    let mut regressing_spool = (first_payload.len() as u32).to_le_bytes().to_vec();
    regressing_spool.extend_from_slice(&first_payload);
    regressing_spool.extend_from_slice(&(regressing_payload.len() as u32).to_le_bytes());
    regressing_spool.extend_from_slice(&regressing_payload);
    let regressing_path = directory.path().join("regressing.lvdt.partial");
    fs::write(&regressing_path, &regressing_spool).context("write regressing lvdt spool")?;
    let regressing_output = directory.path().join("regressing.mcap");
    let error = expect_err(
        derive_raw_evt3_container_with_spools(
            &raw_path,
            &regressing_output,
            &DerivationOptions::default(),
            None,
            Some(&regressing_path),
        ),
        "regressing LVDT spool timestamps must be rejected",
    )?;
    assert!(matches!(
        error,
        DerivationError::LvdtSpoolTimestampRegression { .. }
    ));
    assert!(!regressing_output.exists());
    assert!(!PathBuf::from(format!("{}.incomplete", regressing_output.display())).exists());
    Ok(())
}

#[test]
fn derived_mcap_records_clock_anchors_conditioned_on_shared_host_clock_contract()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-fixture.mcap");
    write_native_fixture(&native_path)?;
    let batch = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 500,
                raw: 1_000,
                host_mono_ns: 1_500_000,
            },
            PiezoSample {
                device_us: 1_500,
                raw: 1_100,
                host_mono_ns: 2_500_000,
            },
        ],
    };
    let encoded = encode_piezo_batch(&batch).context("encode piezo fixture batch")?;
    let mut spool_bytes = (encoded.len() as u32).to_le_bytes().to_vec();
    spool_bytes.extend_from_slice(&encoded);
    for (label, contract, expected_status) in [
        (
            "shared-contract",
            Some(HostClockContract::SharedProcessHostMonotonicV1),
            ClockAlignmentStatus::CrossModal,
        ),
        ("legacy-contract", None, ClockAlignmentStatus::CameraOnly),
    ] {
        let raw_path = directory.path().join(format!("{label}.evt3"));
        let derived_path = directory.path().join(format!("{label}.mcap"));
        let spool = directory.path().join(format!("{label}.piezo.partial"));
        fs::write(&spool, &spool_bytes).context("write piezo fixture spool")?;
        write_raw_container_with_contract(
            &raw_path,
            &native_path,
            [0xcd; 16],
            Vec::new(),
            ContainerVersion::CURRENT,
            &fixture_batches(),
            contract,
        )?;
        let report = derive_raw_evt3_container_with_piezo(
            &raw_path,
            &derived_path,
            &DerivationOptions::default(),
            Some(&spool),
        )
        .context("derive with clock contract")?;
        let expected_contract = contract.unwrap_or(HostClockContract::LegacyProcessLocalOrigins);
        assert_eq!(report.host_clock_contract, expected_contract.as_str());
        let derived_bytes = fs::read(&derived_path).context("read derived anchor MCAP")?;
        let mut anchors = Vec::new();
        for message in
            mcap::MessageStream::new(&derived_bytes).context("open derived anchor messages")?
        {
            let message = message.context("read derived anchor message")?;
            if message.channel.topic == "/clock/anchors" {
                anchors.push(
                    ClockAnchor::decode(message.data.as_ref())
                        .context("decode derived clock anchor")?,
                );
            }
        }
        let expected_piezo_anchors = if contract.is_some() { 2 } else { 0 };
        assert_eq!(
            anchors
                .iter()
                .filter(|anchor| {
                    anchor.source_domain == native_stream_types::clock::ClockDomain::CameraSensorUs
                })
                .count(),
            2,
            "{label} camera anchors"
        );
        assert_eq!(
            anchors
                .iter()
                .filter(|anchor| {
                    anchor.source_domain == native_stream_types::clock::ClockDomain::PiezoDeviceUs
                })
                .count(),
            expected_piezo_anchors,
            "{label} piezo anchors"
        );
        assert_eq!(
            report.clock_anchor_count,
            (2 + expected_piezo_anchors) as u64,
            "{label} report anchor count"
        );
        let alignment =
            ClockAlignment::from_anchors(anchors).context("validate derived anchor alignment")?;
        assert_eq!(
            alignment.summary().alignment_status(),
            expected_status,
            "{label} alignment status"
        );
        let metadata = read_metadata(&derived_bytes)?;
        let derivation = metadata
            .get("raw_derivation")
            .context("raw_derivation metadata")?;
        assert_eq!(
            derivation.get("host_clock_contract").map(String::as_str),
            Some(expected_contract.as_str())
        );
        assert_eq!(
            derivation
                .get("clock_anchors_written")
                .and_then(|value| value.parse::<u64>().ok()),
            Some((2 + expected_piezo_anchors) as u64)
        );
    }
    Ok(())
}

#[test]
fn seeded_sensor_clock_keeps_late_raw_block_timestamps_absolute() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-fixture.mcap");
    let raw_path = directory.path().join("late.evt3");
    let derived_path = directory.path().join("late.mcap");
    write_native_fixture(&native_path)?;
    let (entries, _) = manifest_entries(&native_path)?;
    let spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            device().name,
            device().serial,
        )
        .context("raw EVT3 source identity")?,
        SensorGeometry::new(device().width, device().height).context("raw EVT3 sensor geometry")?,
        CREATED_NS,
        [0xcd; 16],
    )
    .with_sensor_clock_start(SensorClockStartMicros::new(43_444_008))
    .with_manifest_entries(entries);
    let writer = RawEvt3Writer::create(
        &raw_path,
        spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?,
    )
    .context("create late-seed EVT3 writer")?;
    let payload: Vec<u8> = [0x896Fu16, 0x66C3, 0x0009, 0x2811, 0x66C4, 0x2812]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    writer
        .admit_block(
            HostReceipt {
                unix_ns: CREATED_NS + 1,
                monotonic_ns: 1,
            },
            &payload,
        )
        .context("admit late-seed EVT3 block")?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));

    derive_raw_evt3_container(&raw_path, &derived_path, &DerivationOptions::default())
        .context("derive seeded raw EVT3")?;
    let (events, _) = read_replay(&derived_path)?;
    assert_eq!(
        events,
        vec![
            NativeEvent {
                t_us: 43_448_003,
                x: 17,
                y: 9,
                on: true
            },
            NativeEvent {
                t_us: 43_448_004,
                x: 18,
                y: 9,
                on: true
            }
        ]
    );
    Ok(())
}

#[test]
fn derived_attachments_reproduce_native_writer_bytes() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-snapshots.mcap");
    let container_path = directory.path().join("raw-snapshots.evt3");
    let derived_path = directory.path().join("derived-snapshots.mcap");
    let state_packet = configuration_state_packet();
    let capabilities_packet = device_capabilities_packet();
    write_native_fixture_with_configuration(
        &native_path,
        &snapshot_configuration(&state_packet, &capabilities_packet),
    )?;
    write_raw_fixture_with_attachments(
        &container_path,
        &native_path,
        vec![
            RawEvt3Attachment::new(
                AttachmentKind::ConfigurationState,
                "configuration-state.pcapmsg",
                state_packet.clone(),
            ),
            RawEvt3Attachment::new(
                AttachmentKind::DeviceCapabilities,
                "device-capabilities.pcapmsg",
                capabilities_packet.clone(),
            ),
        ],
    )?;

    let report = derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive event MCAP with attachments")?;

    assert_eq!(report.container_version, 2);
    assert_eq!(report.attachment_count, 2);
    assert_eq!(
        report.reproduced_attachments,
        vec![
            "configuration-state.pcapmsg".to_owned(),
            "device-capabilities.pcapmsg".to_owned()
        ]
    );
    assert!(report.unavailable_attachments.is_empty());
    assert_eq!(report.event_count, 6);
    assert_eq!(report.trigger_count, 4);

    let native_bytes = fs::read(&native_path).context("read native MCAP")?;
    let derived_bytes = fs::read(&derived_path).context("read derived MCAP")?;
    let native_attachments = read_attachments(&native_bytes)?;
    let derived_attachments = read_attachments(&derived_bytes)?;
    assert_eq!(derived_attachments.len(), native_attachments.len());
    for name in [
        "configuration-state.pcapmsg",
        "device-capabilities.pcapmsg",
        "device.pcapmsg",
    ] {
        let derived_attachment = derived_attachments
            .get(name)
            .with_context(|| format!("derived attachment {name}"))?;
        let native_attachment = native_attachments
            .get(name)
            .with_context(|| format!("native attachment {name}"))?;
        assert_eq!(
            derived_attachment.media_type, native_attachment.media_type,
            "derived attachment {name} media type differs"
        );
        assert_eq!(
            derived_attachment.data, native_attachment.data,
            "derived attachment {name} payload differs from the native writer"
        );
    }

    let native_metadata = read_metadata(&native_bytes)?;
    let derived_metadata = read_metadata(&derived_bytes)?;
    assert_eq!(
        derived_metadata.get("recording_configuration"),
        native_metadata.get("recording_configuration")
    );
    let derivation = derived_metadata
        .get("raw_derivation")
        .context("derived provenance metadata")?;
    assert_eq!(
        derivation
            .get("provenance_attachments")
            .context("provenance_attachments")?
            .as_str(),
        "reproduced_from_raw_evt3_evidence_v2"
    );
    assert_eq!(
        derivation
            .get("attachment_count")
            .context("attachment_count")?
            .as_str(),
        "2"
    );
    assert_eq!(
        derivation
            .get("reproduced_attachments")
            .context("reproduced_attachments")?
            .as_str(),
        "configuration-state.pcapmsg,device-capabilities.pcapmsg"
    );
    assert_eq!(
        derivation
            .get("unavailable_attachments")
            .context("unavailable_attachments")?
            .as_str(),
        ""
    );

    let inspection = prophesee_events::provenance::inspect(&derived_path, &AtomicBool::new(false))
        .context("inspect derived snapshots")?;
    assert_eq!(
        inspection.configuration_state_packet.as_deref(),
        Some(state_packet.as_slice())
    );
    assert_eq!(
        inspection.device_capabilities_packet.as_deref(),
        Some(capabilities_packet.as_slice())
    );
    assert_eq!(inspection.event_count, 6);
    assert_eq!(inspection.trigger_count, 4);
    println!(
        "attachments_compared=3 configuration_state_bytes={} device_capabilities_bytes={} attachment_payloads_equal=true provenance_status=available",
        state_packet.len(),
        capabilities_packet.len()
    );
    Ok(())
}

#[test]
fn version_one_containers_derive_without_attachment_claims() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-legacy.mcap");
    let container_path = directory.path().join("raw-legacy.evt3");
    let derived_path = directory.path().join("derived-legacy.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture_version(
        &container_path,
        &native_path,
        Vec::new(),
        ContainerVersion::V1,
    )?;
    let report = derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions::default(),
    )
    .context("derive version 1 container")?;
    assert_eq!(report.container_name, "raw-evt3-evidence-v1");
    assert_eq!(report.container_version, 1);
    assert_eq!(report.attachment_count, 0);
    assert!(report.reproduced_attachments.is_empty());
    assert_eq!(
        report.unavailable_attachments,
        vec![
            "configuration-state.pcapmsg".to_owned(),
            "device-capabilities.pcapmsg".to_owned()
        ]
    );
    let derived_bytes = fs::read(&derived_path).context("read derived MCAP")?;
    let derived_metadata = read_metadata(&derived_bytes)?;
    let derivation = derived_metadata
        .get("raw_derivation")
        .context("derived provenance metadata")?;
    assert_eq!(
        derivation
            .get("provenance_attachments")
            .context("provenance_attachments")?
            .as_str(),
        "unavailable_in_raw_evt3_evidence_v1"
    );
    assert_eq!(
        derivation
            .get("provenance_declarations")
            .context("provenance_declarations")?
            .as_str(),
        "stripped_legacy_v1"
    );
    assert_eq!(
        derivation
            .get("primary_artifact")
            .context("primary_artifact")?
            .as_str(),
        "raw_evt3_evidence_v1"
    );
    let attachments = read_attachments(&derived_bytes)?;
    assert!(!attachments.contains_key("configuration-state.pcapmsg"));
    assert!(!attachments.contains_key("device-capabilities.pcapmsg"));
    assert!(attachments.contains_key("device.pcapmsg"));
    Ok(())
}

#[test]
fn attachment_names_outside_the_established_mapping_are_refused() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-renamed.mcap");
    let container_path = directory.path().join("raw-renamed.evt3");
    let derived_path = directory.path().join("derived-renamed.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture_with_attachments(
        &container_path,
        &native_path,
        vec![RawEvt3Attachment::new(
            AttachmentKind::ConfigurationState,
            "renamed-state.pcapmsg",
            configuration_state_packet(),
        )],
    )?;
    let error = expect_err(
        derive_raw_evt3_container(
            &container_path,
            &derived_path,
            &DerivationOptions::default(),
        ),
        "a renamed provenance attachment must be refused",
    )?;
    assert!(matches!(
        &error,
        DerivationError::AttachmentNameMismatch { .. }
    ));
    assert!(
        error
            .to_string()
            .contains("established MCAP attachment name"),
        "{error}"
    );
    assert!(!derived_path.exists());
    Ok(())
}

#[test]
fn strict_derivation_refuses_incomplete_or_truncated_raw_evidence_without_publication()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-fixture.mcap");
    write_native_fixture(&native_path)?;
    let complete = directory.path().join("complete.evt3");
    write_raw_fixture(&complete, &native_path)?;

    let cancelled = directory.path().join("cancelled.evt3");
    let (entries, _) = manifest_entries(&native_path)?;
    let spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            device().name,
            device().serial,
        )
        .context("raw EVT3 source identity")?,
        SensorGeometry::new(device().width, device().height).context("raw EVT3 sensor geometry")?,
        CREATED_NS,
        [0xcd; 16],
    )
    .with_manifest_entries(entries);
    let writer = RawEvt3Writer::create(
        &cancelled,
        spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?,
    )
    .context("create cancelled EVT3 writer")?;
    writer.cancel();
    let receipt = writer.finish();
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Incomplete(_)));
    let cancelled_output = directory.path().join("cancelled.mcap");
    let error = expect_err(
        derive_raw_evt3_container(&cancelled, &cancelled_output, &DerivationOptions::default()),
        "incomplete raw evidence must be refused",
    )?;
    assert_incomplete_evidence(&error)?;
    assert!(!cancelled_output.exists());
    assert!(!PathBuf::from(format!("{}.incomplete", cancelled_output.display())).exists());

    let complete_bytes = fs::read(&complete).context("read complete container")?;
    let recovered = RecoveredRecording::read(&complete).context("recover complete container")?;
    assert!(matches!(recovered.outcome, RecoveryOutcome::Complete(_)));
    let second = recovered.blocks.get(1).context("second recovery block")?;
    let mut missing_block = complete_bytes.clone();
    missing_block.drain(
        second.record_offset_bytes as usize
            ..(second.record_offset_bytes + second.record_bytes) as usize,
    );
    let missing_path = directory.path().join("missing-block.evt3");
    fs::write(&missing_path, missing_block).context("write missing-block container")?;
    let missing_output = directory.path().join("missing-block.mcap");
    let error = expect_err(
        derive_raw_evt3_container(
            &missing_path,
            &missing_output,
            &DerivationOptions::default(),
        ),
        "missing block must be refused",
    )?;
    assert_incomplete_evidence(&error)?;
    assert!(!missing_output.exists());

    let mut truncated = complete_bytes;
    assert!(truncated.len() > 8);
    truncated.truncate(truncated.len() - 8);
    let truncated_path = directory.path().join("truncated.evt3");
    fs::write(&truncated_path, truncated).context("write truncated container")?;
    let truncated_output = directory.path().join("truncated.mcap");
    let error = expect_err(
        derive_raw_evt3_container(
            &truncated_path,
            &truncated_output,
            &DerivationOptions::default(),
        ),
        "truncated completion must be refused",
    )?;
    assert_incomplete_evidence(&error)?;
    assert!(!truncated_output.exists());

    let existing = directory.path().join("existing.mcap");
    fs::write(&existing, b"preserve-existing-derived-output")
        .context("write existing output fixture")?;
    let error = expect_err(
        derive_raw_evt3_container(&complete, &existing, &DerivationOptions::default()),
        "existing output must not be overwritten",
    )?;
    assert!(matches!(
        &error,
        DerivationError::OutputExists { path } if path == &existing
    ));
    assert_eq!(
        fs::read(&existing).context("reread existing output fixture")?,
        b"preserve-existing-derived-output".to_vec()
    );

    let replay_container = directory.path().join("replay.evt3");
    let replay_spec = RawEvt3Spec::new(
        SourceIdentity::new(
            SourceKind::Replay,
            SourceModel::Unknown,
            device().name,
            device().serial,
        )
        .context("raw EVT3 replay source identity")?,
        SensorGeometry::new(device().width, device().height).context("raw EVT3 sensor geometry")?,
        CREATED_NS,
        [0xef; 16],
    );
    let writer = RawEvt3Writer::create(
        &replay_container,
        replay_spec,
        RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?,
    )
    .context("create replay EVT3 writer")?;
    let batches = fixture_batches();
    let first_batch = batches.first().context("first fixture batch")?;
    let payload = encode_batch(&mut Evt3Encoder::new(), first_batch)?;
    writer
        .admit_block(
            HostReceipt {
                unix_ns: CREATED_NS + 1_000_000,
                monotonic_ns: 1_000_000,
            },
            &payload,
        )
        .context("admit replay EVT3 block")?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let replay_output = directory.path().join("replay.mcap");
    let error = expect_err(
        derive_raw_evt3_container(
            &replay_container,
            &replay_output,
            &DerivationOptions::default(),
        ),
        "replay-source raw evidence must not be relabelled",
    )?;
    assert!(matches!(&error, DerivationError::ReplaySource));
    assert!(!replay_output.exists());
    Ok(())
}

fn events_cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_prophesee-events"))
}

fn run_events_cli(arguments: &[&OsStr]) -> anyhow::Result<Output> {
    Command::new(events_cli())
        .args(arguments)
        .output()
        .context("run the events CLI")
}

fn cli_stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn cli_stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_cli_failure(output: &Output, expected: &str) {
    assert!(
        !output.status.success(),
        "expected a nonzero exit: stdout={} stderr={}",
        cli_stdout(output),
        cli_stderr(output)
    );
    let stderr = cli_stderr(output);
    assert!(
        stderr.contains(expected),
        "missing {expected:?} in CLI stderr: {stderr}"
    );
}

#[test]
fn events_cli_exposes_derive_raw_usage_and_rejects_invalid_invocations() -> anyhow::Result<()> {
    let help = run_events_cli(&[OsStr::new("--help")])?;
    assert!(help.status.success(), "{}", cli_stderr(&help));
    assert!(cli_stdout(&help).contains("derive-raw"));
    assert!(cli_stdout(&help).contains("--checkpoint-blocks"));
    assert!(cli_stdout(&help).contains("raw-seek"));

    let missing_seek_input = run_events_cli(&[OsStr::new("raw-seek")])?;
    assert_cli_failure(&missing_seek_input, "Usage");

    let missing_checkpoint = run_events_cli(&[
        OsStr::new("raw-seek"),
        OsStr::new("input.evt3"),
        OsStr::new("--from-block"),
        OsStr::new("1"),
    ])?;
    assert_cli_failure(&missing_checkpoint, "raw-seek requires --checkpoint");

    let missing_from_block = run_events_cli(&[
        OsStr::new("raw-seek"),
        OsStr::new("input.evt3"),
        OsStr::new("--checkpoint"),
        OsStr::new("input.pcapckp"),
    ])?;
    assert_cli_failure(&missing_from_block, "raw-seek requires --from-block");

    let invalid_from_block = run_events_cli(&[
        OsStr::new("raw-seek"),
        OsStr::new("input.evt3"),
        OsStr::new("--checkpoint"),
        OsStr::new("input.pcapckp"),
        OsStr::new("--from-block"),
        OsStr::new("soon"),
    ])?;
    assert_cli_failure(&invalid_from_block, "invalid --from-block");

    let exclusive_recovery = run_events_cli(&[
        OsStr::new("raw-seek"),
        OsStr::new("input.evt3"),
        OsStr::new("--checkpoint"),
        OsStr::new("input.pcapckp"),
        OsStr::new("--from-block"),
        OsStr::new("1"),
        OsStr::new("--resynchronise"),
        OsStr::new("--verify-full"),
    ])?;
    assert_cli_failure(&exclusive_recovery, "mutually exclusive");

    let unknown_seek_option = run_events_cli(&[
        OsStr::new("raw-seek"),
        OsStr::new("input.evt3"),
        OsStr::new("--checkpoint"),
        OsStr::new("input.pcapckp"),
        OsStr::new("--from-block"),
        OsStr::new("1"),
        OsStr::new("--frobnicate"),
        OsStr::new("value"),
    ])?;
    assert_cli_failure(&unknown_seek_option, "Unknown raw-seek option");

    let missing_input = run_events_cli(&[OsStr::new("derive-raw")])?;
    assert_cli_failure(&missing_input, "Usage");

    let missing_output = run_events_cli(&[OsStr::new("derive-raw"), OsStr::new("input.evt3")])?;
    assert_cli_failure(&missing_output, "derive-raw requires --output");

    let missing_value = run_events_cli(&[
        OsStr::new("derive-raw"),
        OsStr::new("input.evt3"),
        OsStr::new("--output"),
    ])?;
    assert_cli_failure(&missing_value, "--output requires a value");

    let zero_interval = run_events_cli(&[
        OsStr::new("derive-raw"),
        OsStr::new("input.evt3"),
        OsStr::new("--output"),
        OsStr::new("derived.mcap"),
        OsStr::new("--checkpoint-blocks"),
        OsStr::new("0"),
    ])?;
    assert_cli_failure(&zero_interval, "must be positive");

    let invalid_interval = run_events_cli(&[
        OsStr::new("derive-raw"),
        OsStr::new("input.evt3"),
        OsStr::new("--output"),
        OsStr::new("derived.mcap"),
        OsStr::new("--checkpoint-blocks"),
        OsStr::new("many"),
    ])?;
    assert_cli_failure(&invalid_interval, "invalid --checkpoint-blocks");

    let unknown_option = run_events_cli(&[
        OsStr::new("derive-raw"),
        OsStr::new("input.evt3"),
        OsStr::new("--output"),
        OsStr::new("derived.mcap"),
        OsStr::new("--frobnicate"),
        OsStr::new("value"),
    ])?;
    assert_cli_failure(&unknown_option, "Unknown derive-raw option");

    let repeated_output = run_events_cli(&[
        OsStr::new("derive-raw"),
        OsStr::new("input.evt3"),
        OsStr::new("--output"),
        OsStr::new("first.mcap"),
        OsStr::new("--output"),
        OsStr::new("second.mcap"),
    ])?;
    assert_cli_failure(&repeated_output, "only once");
    Ok(())
}

#[test]
fn events_cli_refuses_existing_output_and_incomplete_containers() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-cli.mcap");
    let container_path = directory.path().join("raw-cli.evt3");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;

    let existing = directory.path().join("existing.mcap");
    fs::write(&existing, b"preserve-existing-derived-output")
        .context("write existing output fixture")?;
    let refused = run_events_cli(&[
        OsStr::new("derive-raw"),
        container_path.as_os_str(),
        OsStr::new("--output"),
        existing.as_os_str(),
    ])?;
    assert_cli_failure(&refused, "already exists");
    assert_eq!(
        fs::read(&existing).context("reread existing output fixture")?,
        b"preserve-existing-derived-output".to_vec()
    );

    let truncated = directory.path().join("truncated.evt3");
    let mut bytes = fs::read(&container_path).context("read complete container")?;
    assert!(bytes.len() > 8);
    bytes.truncate(bytes.len() - 8);
    fs::write(&truncated, bytes).context("write truncated container")?;
    let truncated_output = directory.path().join("truncated.mcap");
    let refused = run_events_cli(&[
        OsStr::new("derive-raw"),
        truncated.as_os_str(),
        OsStr::new("--output"),
        truncated_output.as_os_str(),
    ])?;
    assert_cli_failure(&refused, "incomplete");
    assert!(!truncated_output.exists());
    assert!(!PathBuf::from(format!("{}.incomplete", truncated_output.display())).exists());

    let absent = directory.path().join("absent.evt3");
    let absent_output = directory.path().join("absent.mcap");
    let refused = run_events_cli(&[
        OsStr::new("derive-raw"),
        absent.as_os_str(),
        OsStr::new("--output"),
        absent_output.as_os_str(),
    ])?;
    assert_cli_failure(&refused, "raw EVT3 container I/O failed");
    assert!(!absent_output.exists());
    Ok(())
}

#[test]
fn events_cli_derives_the_existing_raw_fixture_end_to_end() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-cli-end-to-end.mcap");
    let container_path = directory.path().join("raw-cli-end-to-end.evt3");
    let derived_path = directory.path().join("derived-cli-end-to-end.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;

    let output = Command::new(events_cli())
        .arg("derive-raw")
        .arg(&container_path)
        .arg("--output")
        .arg(&derived_path)
        .arg("--checkpoint-blocks")
        .arg("1")
        .output()
        .context("run derive-raw")?;
    assert!(
        output.status.success(),
        "derive-raw failed: stdout={} stderr={}",
        cli_stdout(&output),
        cli_stderr(&output)
    );
    let stdout = cli_stdout(&output);
    for expected in [
        "Raw EVT3 derivation complete",
        "container: raw-evt3-evidence-v2 version=2",
        "decoded: events=6 triggers=4",
        "attachments: present=0",
        "checkpoint_sidecar:",
        "output_bytes=",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }
    assert!(derived_path.is_file());
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    assert!(sidecar_path.is_file());
    assert_eq!(
        read_checkpoint_sidecar(&sidecar_path)
            .context("read CLI checkpoint sidecar")?
            .len(),
        2
    );
    assert!(!PathBuf::from(format!("{}.incomplete", derived_path.display())).exists());
    let inspection = prophesee_events::provenance::inspect(&derived_path, &AtomicBool::new(false))
        .context("inspect CLI-derived MCAP")?;
    assert_eq!(inspection.event_count, 6);
    assert_eq!(inspection.trigger_count, 4);
    assert_eq!(inspection.completion, CompletionClassification::Verified);
    println!(
        "cli_derivation_events=6 cli_derivation_triggers=4 container_version=2 output={}",
        derived_path.display()
    );
    Ok(())
}

fn container_geometry(recording: &RawEvt3Recording) -> anyhow::Result<(u16, u16)> {
    Ok((
        u16::try_from(recording.header.geometry.width_px()).context("container width")?,
        u16::try_from(recording.header.geometry.height_px()).context("container height")?,
    ))
}

fn decode_sequential_range(
    recording: &RawEvt3Recording,
    from_block_sequence: u64,
) -> anyhow::Result<(Vec<NativeEvent>, Vec<NativeTrigger>)> {
    let (width, height) = container_geometry(recording)?;
    let mut decoder =
        Evt3Decoder::new(width, height, 1).context("create sequential EVT3 decoder")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut selected_events = Vec::new();
    let mut selected_triggers = Vec::new();
    for block in &recording.blocks {
        decoder
            .decode_block(block, &mut events, &mut triggers)
            .context("decode sequential EVT3 block")?;
        if block.sequence >= from_block_sequence {
            selected_events.extend(events.iter().copied());
            selected_triggers.extend(triggers.iter().copied());
        }
    }
    Ok((selected_events, selected_triggers))
}

fn hex_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn overflow_batches() -> Vec<NativeBatch> {
    let base = (1_u64 << 24) - 120;
    let event = |t_us: u64, x: u16, y: u16, on: bool| NativeEvent { t_us, x, y, on };
    vec![
        batch(vec![event(base, 1, 1, true)], Vec::new(), base),
        batch(vec![event(base + 20, 2, 2, false)], Vec::new(), base + 20),
        batch(vec![event(base + 200, 3, 3, true)], Vec::new(), base + 200),
        batch(vec![event(base + 400, 4, 4, false)], Vec::new(), base + 400),
    ]
}

#[test]
fn derivation_publishes_a_bound_checkpoint_sidecar_without_overwriting() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-sidecar.mcap");
    let container_path = directory.path().join("raw-sidecar.evt3");
    let derived_path = directory.path().join("derived-sidecar.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;
    let report = derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive with a checkpoint sidecar")?;
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    assert_eq!(report.checkpoint_sidecar, sidecar_path);
    assert_eq!(report.checkpoint_index.len(), 2);
    assert!(report.checkpoint_sidecar_bytes > 0);
    assert_eq!(
        report.checkpoint_sidecar_bytes,
        fs::metadata(&sidecar_path)
            .context("sidecar metadata")?
            .len()
    );
    let index = read_checkpoint_sidecar(&sidecar_path).context("read published sidecar")?;
    assert_eq!(index, report.checkpoint_index);
    let binding = index.binding().context("published sidecar is bound")?;
    let container_bytes = fs::read(&container_path).context("read raw container")?;
    assert_eq!(binding.container_bytes, container_bytes.len() as u64);
    assert_eq!(hex_text(&binding.container_sha256), report.container_sha256);
    assert_eq!(hex_text(&binding.session_id), report.session_id);
    for entry in fs::read_dir(directory.path()).context("read fixture directory")? {
        let name = entry.context("directory entry")?.file_name();
        assert!(
            !name.to_string_lossy().contains(".staging"),
            "staging residue survived: {}",
            name.to_string_lossy()
        );
    }

    let encoded = fs::read(&sidecar_path).context("read sidecar bytes")?;
    let corrupted_path = directory.path().join("corrupted.pcapckp");
    let mut corrupted = encoded.clone();
    let last = corrupted
        .len()
        .checked_sub(1)
        .context("sidecar trailing byte offset")?;
    let last_byte = corrupted
        .get_mut(last)
        .context("sidecar trailing byte bounds")?;
    *last_byte ^= 0xff;
    fs::write(&corrupted_path, corrupted).context("write corrupted sidecar")?;
    let error = expect_err(
        read_checkpoint_sidecar(&corrupted_path),
        "corrupted sidecar checksum must be rejected",
    )?;
    assert!(matches!(
        error,
        CheckpointSidecarError::Checkpoint(CheckpointError::InvalidCrc)
    ));
    let header_corrupted_path = directory.path().join("header-corrupted.pcapckp");
    let mut header_corrupted = encoded.clone();
    let header_byte = header_corrupted
        .get_mut(40)
        .context("sidecar header byte bounds")?;
    *header_byte ^= 0xff;
    fs::write(&header_corrupted_path, header_corrupted)
        .context("write header-corrupted sidecar")?;
    let error = expect_err(
        read_checkpoint_sidecar(&header_corrupted_path),
        "corrupted sidecar header checksum must be rejected",
    )?;
    assert!(matches!(
        error,
        CheckpointSidecarError::Checkpoint(CheckpointError::InvalidHeaderCrc)
    ));
    let truncated_path = directory.path().join("truncated.pcapckp");
    fs::write(
        &truncated_path,
        encoded
            .get(..16)
            .context("truncated sidecar prefix bounds")?,
    )
    .context("write truncated sidecar")?;
    let error = expect_err(
        read_checkpoint_sidecar(&truncated_path),
        "truncated sidecar must be rejected",
    )?;
    assert!(matches!(
        error,
        CheckpointSidecarError::Checkpoint(CheckpointError::Truncated)
    ));

    let second_output = directory.path().join("second.mcap");
    let second_sidecar = checkpoint_sidecar_path(&second_output);
    fs::write(&second_sidecar, b"preserve-existing-sidecar")
        .context("write existing sidecar fixture")?;
    let error = expect_err(
        derive_raw_evt3_container(
            &container_path,
            &second_output,
            &DerivationOptions::default(),
        ),
        "an existing checkpoint sidecar must not be overwritten",
    )?;
    assert!(matches!(
        error,
        DerivationError::CheckpointSidecarExists { path } if path == second_sidecar
    ));
    assert_eq!(
        fs::read(&second_sidecar).context("reread existing sidecar fixture")?,
        b"preserve-existing-sidecar".to_vec()
    );
    assert!(!second_output.exists());

    let truncated_container = directory.path().join("truncated-seek.evt3");
    let mut truncated = container_bytes.clone();
    assert!(truncated.len() > 8);
    truncated.truncate(truncated.len() - 8);
    fs::write(&truncated_container, truncated).context("write truncated seek container")?;
    let output = run_events_cli(&[
        OsStr::new("raw-seek"),
        truncated_container.as_os_str(),
        OsStr::new("--checkpoint"),
        sidecar_path.as_os_str(),
        OsStr::new("--from-block"),
        OsStr::new("1"),
    ])?;
    assert_cli_failure(&output, "incomplete");
    println!(
        "sidecar_bytes={} checkpoints={} bound=true corruption_refused=true overwrite_refused=true",
        report.checkpoint_sidecar_bytes,
        report.checkpoint_index.len()
    );
    Ok(())
}

#[test]
fn checkpoint_sidecars_cannot_seek_a_different_raw_container() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-binding.mcap");
    let first_path = directory.path().join("raw-binding-first.evt3");
    let second_path = directory.path().join("raw-binding-second.evt3");
    let derived_path = directory.path().join("derived-binding.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture_with_session(&first_path, &native_path, [0xab; 16], &fixture_batches())?;
    write_raw_fixture_with_session(&second_path, &native_path, [0xcd; 16], &fixture_batches())?;
    derive_raw_evt3_container(
        &first_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive first container")?;
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    let index = read_checkpoint_sidecar(&sidecar_path).context("read sidecar")?;
    let second = RawEvt3Recording::read(&second_path).context("read second container")?;
    let error = expect_err(
        seek_raw_evt3_tail(&second, &index, 1, false, |_| {}),
        "a sidecar must not seek another container",
    )?;
    assert!(matches!(error, RawSeekError::SessionMismatch { .. }));
    assert!(
        error
            .to_string()
            .contains("does not match container session")
    );

    let output = run_events_cli(&[
        OsStr::new("raw-seek"),
        second_path.as_os_str(),
        OsStr::new("--checkpoint"),
        sidecar_path.as_os_str(),
        OsStr::new("--from-block"),
        OsStr::new("2"),
    ])?;
    assert_cli_failure(&output, "does not match container session");
    println!("foreign_container_refused=true typed=SessionMismatch");
    Ok(())
}

#[test]
fn raw_seek_resumes_from_a_published_checkpoint_with_an_exact_tail() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-seek.mcap");
    let container_path = directory.path().join("raw-seek.evt3");
    let derived_path = directory.path().join("derived-seek.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;
    derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive seekable container")?;
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    let recording = RawEvt3Recording::read(&container_path).context("read raw container")?;
    let index = read_checkpoint_sidecar(&sidecar_path).context("read sidecar")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let report = seek_raw_evt3_tail(&recording, &index, 1, false, |decoded| {
        events.extend_from_slice(decoded.events);
        triggers.extend_from_slice(decoded.triggers);
    })
    .context("seek from the published checkpoint")?;
    let (expected_events, expected_triggers) = decode_sequential_range(&recording, 1)?;
    assert_eq!(report.checkpoint_next_block_sequence, 1);
    assert_eq!(report.first_block_sequence, Some(1));
    assert_eq!(report.last_block_sequence, Some(1));
    assert_eq!(events, expected_events);
    assert_eq!(triggers, expected_triggers);
    assert_eq!(report.event_count, 3);
    assert_eq!(report.trigger_count, 2);
    assert_eq!(
        report.digest_sha256,
        sequential_tail_digest(&recording, 1).context("sequential tail digest")?
    );

    let output = run_events_cli(&[
        OsStr::new("raw-seek"),
        container_path.as_os_str(),
        OsStr::new("--checkpoint"),
        sidecar_path.as_os_str(),
        OsStr::new("--from-block"),
        OsStr::new("1"),
        OsStr::new("--verify-full"),
    ])?;
    assert!(
        output.status.success(),
        "raw-seek failed: stdout={} stderr={}",
        cli_stdout(&output),
        cli_stderr(&output)
    );
    let stdout = cli_stdout(&output);
    for expected in [
        "Raw EVT3 seek complete",
        "tail: blocks=1 events=3 triggers=2",
        "verification: sequential_tail_exact=true",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }
    println!(
        "seek_tail_blocks=1 events=3 triggers=2 digest={} exact=true",
        report.digest_sha256
    );
    Ok(())
}

#[test]
fn raw_seek_resumes_across_the_evt3_timestamp_overflow() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-overflow.mcap");
    let container_path = directory.path().join("raw-overflow.evt3");
    let derived_path = directory.path().join("derived-overflow.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture_with_session(
        &container_path,
        &native_path,
        [0xab; 16],
        &overflow_batches(),
    )?;
    derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive overflow fixture")?;
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    let index = read_checkpoint_sidecar(&sidecar_path).context("read sidecar")?;
    assert_eq!(index.len(), 4);
    let after_overflow = index
        .entries()
        .iter()
        .find(|checkpoint| checkpoint.next_block_sequence == 3)
        .context("checkpoint after the overflow block")?;
    assert!(
        after_overflow.sensor_time_us > 1 << 24,
        "checkpoint must be captured above the 24-bit boundary"
    );
    assert_eq!(after_overflow.state.overflows, 1);

    let recording = RawEvt3Recording::read(&container_path).context("read overflow container")?;
    let mut events = Vec::new();
    let report = seek_raw_evt3_tail(&recording, &index, 3, false, |decoded| {
        events.extend_from_slice(decoded.events);
    })
    .context("resume after the overflow")?;
    let (expected_events, _) = decode_sequential_range(&recording, 3)?;
    assert_eq!(events, expected_events);
    assert_eq!(report.event_count, 1);
    assert_eq!(report.first_event_us, Some((1 << 24) + 280));
    assert_eq!(
        report.digest_sha256,
        sequential_tail_digest(&recording, 3).context("sequential tail digest")?
    );

    let mut crossing_events = Vec::new();
    let crossing = seek_raw_evt3_tail(&recording, &index, 2, false, |decoded| {
        crossing_events.extend_from_slice(decoded.events);
    })
    .context("resume before and cross the overflow")?;
    let (expected_crossing, _) = decode_sequential_range(&recording, 2)?;
    assert_eq!(crossing_events, expected_crossing);
    assert_eq!(crossing.event_count, 2);
    assert_eq!(
        crossing_events
            .iter()
            .map(|event| event.t_us)
            .collect::<Vec<_>>(),
        vec![(1 << 24) - 120 + 200, (1 << 24) - 120 + 400]
    );

    let output = run_events_cli(&[
        OsStr::new("raw-seek"),
        container_path.as_os_str(),
        OsStr::new("--checkpoint"),
        sidecar_path.as_os_str(),
        OsStr::new("--from-block"),
        OsStr::new("3"),
        OsStr::new("--verify-full"),
    ])?;
    assert!(
        output.status.success(),
        "raw-seek overflow failed: stdout={} stderr={}",
        cli_stdout(&output),
        cli_stderr(&output)
    );
    let stdout = cli_stdout(&output);
    assert!(stdout.contains("sequential_tail_exact=true"), "{stdout}");
    assert!(stdout.contains("overflows"), "checkpoint state is printed");
    println!(
        "overflow_checkpoint_us={} overflows={} resumed_events={} exact=true",
        after_overflow.sensor_time_us, after_overflow.state.overflows, crossing.event_count
    );
    Ok(())
}

#[test]
fn raw_seek_resynchronises_a_partial_block_and_refuses_the_gap_without_recovery()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temp directory")?;
    let native_path = directory.path().join("native-partial.mcap");
    let container_path = directory.path().join("raw-partial.evt3");
    let derived_path = directory.path().join("derived-partial.mcap");
    write_native_fixture(&native_path)?;
    write_raw_fixture(&container_path, &native_path)?;
    derive_raw_evt3_container(
        &container_path,
        &derived_path,
        &DerivationOptions {
            checkpoint_interval_blocks: 1,
        },
    )
    .context("derive partial fixture")?;
    let sidecar_path = checkpoint_sidecar_path(&derived_path);
    let index = read_checkpoint_sidecar(&sidecar_path).context("read sidecar")?;
    let checkpoint = *index
        .at_or_before(1)
        .context("checkpoint before the partial block")?;
    let recording = RawEvt3Recording::read(&container_path).context("read raw container")?;
    let mut partial = recording
        .blocks
        .get(1)
        .context("second raw container block")?
        .clone();
    let mut words: Vec<u16> = partial
        .payload
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    let first_y = words
        .iter()
        .position(|word| word >> 12 == 0)
        .context("first Y word in the encoded block")?;
    words.remove(first_y);
    partial.payload = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    partial.sequence = 2;

    let (width, height) = container_geometry(&recording)?;
    let mut sequential =
        Evt3Decoder::new(width, height, 1).context("create sequential EVT3 decoder")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let first_block = recording
        .blocks
        .first()
        .context("first raw container block")?;
    sequential
        .decode_block(first_block, &mut events, &mut triggers)
        .context("decode first raw container block")?;
    sequential
        .decode_block(&partial, &mut events, &mut triggers)
        .context("decode partial raw container block")?;
    let expected_suffix = events.get(1..).context("decoded suffix events")?.to_vec();
    assert!(!expected_suffix.is_empty());

    let mut recovered = Vec::new();
    let report = seek_evt3_tail(
        width,
        height,
        index.interval_blocks(),
        &checkpoint,
        std::slice::from_ref(&partial),
        true,
        |decoded| recovered.extend_from_slice(decoded.events),
    )
    .context("resynchronise the partial block")?;
    assert_eq!(report.resynchronisations, 1);
    assert_eq!(report.discontinuities.len(), 1);
    let discontinuity = report
        .discontinuities
        .first()
        .context("first seek discontinuity")?;
    assert_eq!(discontinuity.expected_sequence, 1);
    assert_eq!(discontinuity.found_sequence, 2);
    assert_eq!(report.suppressed_events, 1);
    assert_eq!(recovered, expected_suffix);

    let error = expect_err(
        seek_evt3_tail(
            width,
            height,
            index.interval_blocks(),
            &checkpoint,
            std::slice::from_ref(&partial),
            false,
            |_| {},
        ),
        "a block gap must be refused without explicit recovery",
    )?;
    assert!(matches!(
        error,
        RawSeekError::SequenceDiscontinuity {
            expected: 1,
            found: 2
        }
    ));
    println!(
        "partial_block_suppressed={} recovered_events={} gap_refused=true",
        report.suppressed_events,
        recovered.len()
    );
    Ok(())
}
