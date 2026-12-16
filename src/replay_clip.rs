#[path = "replay_clip/policy.rs"]
mod policy;
#[path = "replay_clip/writer.rs"]
mod writer;

#[allow(unused_imports)]
pub use self::policy::{ClipError, ClipInputIdentity, ClipMode, ClipProgress, ClipReceipt};
#[allow(unused_imports)]
pub use self::writer::export_clip;

#[cfg(test)]
mod tests {
    use super::*;
    use mcap::Summary;
    use native_replay::NativeReplayReader;
    use native_replay::fixture::{FixtureConfig, write_fixture};
    use std::{
        fs,
        sync::{Arc, atomic::AtomicBool},
    };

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
        assert!(
            attachments
                .iter()
                .any(|name| name == native_stream_types::mcap_contract::COMPLETION_ATTACHMENT_NAME)
        );
        assert!(
            attachments
                .iter()
                .any(|name| name == native_stream_types::mcap_contract::DEVICE_ATTACHMENT_NAME)
        );
    }

    #[test]
    fn export_clip_rejects_invalid_windows_and_filtered_without_filters() {
        let directory = tempfile::tempdir().expect("tempdir");
        let input = directory.path().join("source.mcap");
        let output = directory.path().join("clip.mcap");
        let cancel = Arc::new(AtomicBool::new(false));
        assert!(matches!(
            export_clip(
                &input,
                &output,
                5,
                5,
                ClipMode::OriginalEvents,
                &[],
                1,
                &cancel,
                |_| {},
            ),
            Err(ClipError::Rejected(message)) if message.contains("greater than start")
        ));
        assert!(matches!(
            export_clip(
                &input,
                &output,
                1,
                5,
                ClipMode::FilteredDerived,
                &[],
                1,
                &cancel,
                |_| {},
            ),
            Err(ClipError::Rejected(message)) if message.contains("at least one explicit filter")
        ));
        assert!(!output.exists());
    }
}
