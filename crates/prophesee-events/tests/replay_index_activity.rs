use std::fs;
use std::sync::Arc;
use std::time::Instant;

use native_recording::NativeRecorder;
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeEvent, NativeRecordingConfiguration,
};
use prophesee_events::replay_index::{ReplayIndexError, build_replay_index};

const HEADER_BYTES: usize = 140;
const ENTRY_BYTES: usize = 51;
const CHANNEL_BYTES: usize = 10;
const BIN_COUNT: usize = 256;
const ACTIVITY_BYTES: usize = BIN_COUNT * 2 * size_of::<u64>();

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        data[offset..offset + 4]
            .try_into()
            .expect("four-byte field"),
    )
}

fn u64_at(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        data[offset..offset + 8]
            .try_into()
            .expect("eight-byte field"),
    )
}

#[test]
fn replay_index_activity_bins_match_event_timestamps_across_an_empty_leading_chunk() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let source = directory.path().join("activity.mcap");
    let index = directory.path().join("activity.idx");
    let device = NativeDeviceInfo {
        name: "activity-fixture".into(),
        serial: "replay-index-test".into(),
        width: 4,
        height: 3,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder =
        NativeRecorder::start(&source, &device, Some(&configuration)).expect("start recorder");
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![
                NativeEvent {
                    t_us: 0,
                    x: 0,
                    y: 0,
                    on: true,
                },
                NativeEvent {
                    t_us: 10_000,
                    x: 1,
                    y: 0,
                    on: false,
                },
                NativeEvent {
                    t_us: 1_280_000,
                    x: 2,
                    y: 0,
                    on: true,
                },
                NativeEvent {
                    t_us: 2_559_999,
                    x: 3,
                    y: 0,
                    on: false,
                },
            ],
            triggers: Vec::new(),
            sensor_clock_us: 2_559_999,
            received_at: Instant::now(),
            health: None,
        }))
        .expect("submit events");
    recorder.finish().expect("finish recording");

    build_replay_index(&source, &index).expect("build replay index");
    let data = fs::read(&index).expect("read replay index");
    assert_eq!(&data[..8], b"PCAPRIDX");
    assert_eq!(u32_at(&data, 8), 3);
    assert_eq!(u32_at(&data, 12), HEADER_BYTES as u32);
    assert_eq!(u64_at(&data, 112), 0);
    assert_eq!(u64_at(&data, 120), 2_559_999);
    let entry_count = usize::try_from(u64_at(&data, 80)).expect("entry count");
    let channel_count = u32_at(&data, 128) as usize;
    assert_eq!(entry_count, 1);
    let activity_start = HEADER_BYTES + entry_count * ENTRY_BYTES + channel_count * CHANNEL_BYTES;
    assert_eq!(data.len(), activity_start + ACTIVITY_BYTES);
    let on = (0..BIN_COUNT)
        .map(|bin| u64_at(&data, activity_start + bin * 8))
        .collect::<Vec<_>>();
    let off = (0..BIN_COUNT)
        .map(|bin| u64_at(&data, activity_start + BIN_COUNT * 8 + bin * 8))
        .collect::<Vec<_>>();
    assert_eq!(on.iter().sum::<u64>(), 2);
    assert_eq!(off.iter().sum::<u64>(), 2);
    assert_eq!(on[0], 1);
    assert_eq!(on[128], 1);
    assert_eq!(off[1], 1);
    assert_eq!(off[255], 1);
}

#[test]
fn replay_index_missing_source_preserves_the_io_source() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let error = build_replay_index(
        &directory.path().join("missing.mcap"),
        &directory.path().join("missing.idx"),
    )
    .expect_err("a missing source must be rejected");
    let ReplayIndexError::InspectSource { source } = &error else {
        panic!("expected source inspection failure, got {error}");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn replay_index_truncated_source_is_typed_and_publishes_nothing() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let source = directory.path().join("truncated.mcap");
    let index = directory.path().join("truncated.idx");
    fs::write(&source, b"PCAP").expect("truncated fixture");
    let error = build_replay_index(&source, &index).expect_err("truncated source must be rejected");
    assert!(matches!(&error, ReplayIndexError::TruncatedSource { .. }));
    assert!(!index.exists());
}

#[test]
fn replay_index_schema_mismatch_is_typed_and_publishes_nothing() {
    use std::collections::BTreeMap;

    use mcap::{WriteOptions, Writer as McapWriter, records::Metadata};

    let directory = tempfile::tempdir().expect("temporary directory");
    let source = directory.path().join("schema.mcap");
    let index = directory.path().join("schema.idx");
    let mut writer = McapWriter::with_options(
        fs::File::create(&source).expect("create schema fixture"),
        WriteOptions::new(),
    )
    .expect("create MCAP writer");
    let schema = writer
        .add_schema(
            "speckle.events.v1",
            "speckle-bin-v1",
            b"XVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64",
        )
        .expect("add mismatched schema");
    writer
        .add_channel(schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .expect("add events channel");
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: BTreeMap::from([
                ("sensor_width".into(), "4".into()),
                ("sensor_height".into(), "3".into()),
                ("events_total".into(), "0".into()),
                ("triggers_total".into(), "0".into()),
            ]),
        })
        .expect("write run stats");
    writer.finish().expect("finish schema fixture");
    let error =
        build_replay_index(&source, &index).expect_err("mismatched schema must be rejected");
    let ReplayIndexError::SchemaMismatch { topic, expected } = &error else {
        panic!("expected schema mismatch, got {error}");
    };
    assert_eq!(topic, "/events");
    assert_eq!(*expected, "EVB1");
    assert!(!index.exists());
}

fn write_replay_index_source(source: &std::path::Path) {
    let device = NativeDeviceInfo {
        name: "activity-fixture".into(),
        serial: "replay-index-test".into(),
        width: 4,
        height: 3,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder =
        NativeRecorder::start(source, &device, Some(&configuration)).expect("start recorder");
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 0,
                x: 0,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 0,
            received_at: Instant::now(),
            health: None,
        }))
        .expect("submit events");
    recorder.finish().expect("finish recording");
}

#[test]
fn replay_index_refuses_to_overwrite_existing_destination() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let source = directory.path().join("source.mcap");
    let index = directory.path().join("source.idx");
    write_replay_index_source(&source);
    fs::write(&index, b"known-good-index").expect("existing index fixture");
    let error =
        build_replay_index(&source, &index).expect_err("existing index must not be replaced");
    assert!(matches!(
        &error,
        ReplayIndexError::DestinationExists { destination } if destination == &index
    ));
    assert_eq!(
        fs::read(&index).expect("preserved index"),
        b"known-good-index"
    );
}

#[test]
fn replay_index_writes_durable_exclusive_output_with_no_temporary_files() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let source = directory.path().join("source.mcap");
    let index = directory.path().join("source.idx");
    write_replay_index_source(&source);
    build_replay_index(&source, &index).expect("build replay index");
    let entries = fs::read_dir(directory.path())
        .expect("directory entries")
        .map(|entry| entry.expect("entry").file_name())
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(entries.iter().any(|name| name == "source.idx"));
    assert!(entries.iter().any(|name| name == "source.mcap"));
}
