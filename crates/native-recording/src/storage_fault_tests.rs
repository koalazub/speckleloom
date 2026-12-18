use super::*;
use crate::completion_marker::CompletionMarkerOperation;
use crate::storage::{
    RealRecordingStorage, RecordingDirectory, RecordingFile, RecordingFileHandle, RecordingStorage,
};
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeEvent, NativeRecordingConfiguration, NativeTrigger,
};
use std::{
    error::Error as StdError,
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultOperation {
    CreateOutput,
    CloneOutput,
    Write,
    Seek,
    Flush,
    SyncFile,
    OpenDirectory,
    SyncDirectory,
    InspectOutput,
    BeginMarkers,
    FinishMarkers,
    AbortMarkers,
    RemoveOutput,
}

#[derive(Clone, Copy)]
struct FaultPlan {
    operation: FaultOperation,
    skip: usize,
    message: &'static str,
}

#[derive(Default)]
struct FaultState {
    plans: Vec<FaultPlan>,
}

struct FaultController {
    state: Mutex<FaultState>,
}

impl FaultController {
    fn new() -> Self {
        Self {
            state: Mutex::new(FaultState::default()),
        }
    }

    fn lock_state(&self) -> io::Result<std::sync::MutexGuard<'_, FaultState>> {
        match self.state.lock() {
            Ok(state) => Ok(state),
            Err(poisoned) => Err(io::Error::other(poisoned.to_string())),
        }
    }

    fn arm(&self, operation: FaultOperation, skip: usize, message: &'static str) -> io::Result<()> {
        let mut state = self.lock_state()?;
        state.plans.push(FaultPlan {
            operation,
            skip,
            message,
        });
        Ok(())
    }

    fn check(&self, operation: FaultOperation) -> io::Result<()> {
        let mut state = self.lock_state()?;
        let Some(index) = state
            .plans
            .iter()
            .position(|plan| plan.operation == operation)
        else {
            return Ok(());
        };
        let Some(plan) = state.plans.get_mut(index) else {
            return Ok(());
        };
        if plan.skip > 0 {
            plan.skip -= 1;
            return Ok(());
        }
        let message = plan.message;
        state.plans.swap_remove(index);
        Err(io::Error::other(message))
    }
}

struct FaultRecordingStorage {
    controller: Arc<FaultController>,
    real: RealRecordingStorage,
}

impl FaultRecordingStorage {
    fn new(controller: Arc<FaultController>) -> Self {
        Self {
            controller,
            real: RealRecordingStorage::new(),
        }
    }
}

impl RecordingStorage for FaultRecordingStorage {
    fn create_output(&self, path: &Path) -> io::Result<RecordingFile> {
        self.controller.check(FaultOperation::CreateOutput)?;
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(RecordingFile::new(Box::new(FaultRecordingFile {
            file,
            controller: Arc::clone(&self.controller),
        })))
    }

    fn open_directory(&self, path: &Path) -> io::Result<Box<dyn RecordingDirectory>> {
        self.controller.check(FaultOperation::OpenDirectory)?;
        let file = File::open(path)?;
        Ok(Box::new(FaultRecordingDirectory {
            file,
            controller: Arc::clone(&self.controller),
        }))
    }

    fn begin_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        if let Err(error) = self.controller.check(FaultOperation::BeginMarkers) {
            return Err(CompletionMarkerError::Io(MarkerIoError::new(
                CompletionMarkerOperation::ReserveMarker,
                path,
                error,
            )));
        }
        self.real.begin_completion_markers(path)
    }

    fn finish_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        if let Err(error) = self.controller.check(FaultOperation::FinishMarkers) {
            return Err(CompletionMarkerError::Io(MarkerIoError::new(
                CompletionMarkerOperation::SyncDirectory,
                path,
                error,
            )));
        }
        self.real.finish_completion_markers(path)
    }

    fn abort_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        if let Err(error) = self.controller.check(FaultOperation::AbortMarkers) {
            return Err(CompletionMarkerError::Io(MarkerIoError::new(
                CompletionMarkerOperation::RemoveMarker,
                path,
                error,
            )));
        }
        self.real.abort_completion_markers(path)
    }

    fn remove_output(&self, path: &Path) -> io::Result<()> {
        self.controller.check(FaultOperation::RemoveOutput)?;
        self.real.remove_output(path)
    }
}

struct FaultRecordingFile {
    file: File,
    controller: Arc<FaultController>,
}

impl Write for FaultRecordingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.controller.check(FaultOperation::Write)?;
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.controller.check(FaultOperation::Flush)?;
        self.file.flush()
    }
}

impl Seek for FaultRecordingFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.controller.check(FaultOperation::Seek)?;
        self.file.seek(position)
    }
}

impl RecordingFileHandle for FaultRecordingFile {
    fn sync_all(&mut self) -> io::Result<()> {
        self.controller.check(FaultOperation::SyncFile)?;
        self.file.sync_all()
    }

    fn metadata_len(&self) -> io::Result<u64> {
        self.controller.check(FaultOperation::InspectOutput)?;
        self.file.metadata().map(|metadata| metadata.len())
    }

    fn try_clone(&self) -> io::Result<Box<dyn RecordingFileHandle>> {
        self.controller.check(FaultOperation::CloneOutput)?;
        let file = self.file.try_clone()?;
        Ok(Box::new(FaultRecordingFile {
            file,
            controller: Arc::clone(&self.controller),
        }))
    }
}

struct FaultRecordingDirectory {
    file: File,
    controller: Arc<FaultController>,
}

impl RecordingDirectory for FaultRecordingDirectory {
    fn sync_all(&self) -> io::Result<()> {
        self.controller.check(FaultOperation::SyncDirectory)?;
        self.file.sync_all()
    }
}

fn test_error(message: impl Into<String>) -> Box<dyn StdError> {
    let message: String = message.into();
    message.into()
}

fn required<T>(value: Option<T>, context: &str) -> Result<T, Box<dyn StdError>> {
    match value {
        Some(value) => Ok(value),
        None => Err(test_error(format!("missing {context}"))),
    }
}

fn chain_has_io_message(error: &(dyn StdError + 'static), expected: &str) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(io_error) = error.downcast_ref::<io::Error>()
            && io_error.to_string().contains(expected)
        {
            return true;
        }
        current = StdError::source(error);
    }
    false
}

fn device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-fault-fixture".into(),
        serial: "native-recording-fault-test".into(),
        width: 16,
        height: 16,
    }
}

fn configuration() -> NativeRecordingConfiguration {
    NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    }
}

fn batch() -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events: vec![
            NativeEvent {
                t_us: 1_000_000,
                x: 1,
                y: 2,
                on: true,
            },
            NativeEvent {
                t_us: 1_000_010,
                x: 3,
                y: 4,
                on: false,
            },
        ],
        triggers: vec![NativeTrigger {
            t_us: 1_000_005,
            id: 2,
            rising: true,
        }],
        sensor_clock_us: 1_000_010,
        received_at: Instant::now(),
        health: None,
    })
}

fn fault_storage() -> (Arc<dyn RecordingStorage>, Arc<FaultController>) {
    let controller = Arc::new(FaultController::new());
    let storage: Arc<dyn RecordingStorage> =
        Arc::new(FaultRecordingStorage::new(Arc::clone(&controller)));
    (storage, controller)
}

fn start_with_storage(
    path: &Path,
    storage: &Arc<dyn RecordingStorage>,
) -> Result<NativeRecorder, NativeRecordingError> {
    NativeRecorder::start_with_storage(path, &device(), Some(&configuration()), Arc::clone(storage))
}

#[test]
fn writer_create_fault_preserves_typed_io_source_and_creates_no_files()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("create-fault.mcap");
    let (storage, controller) = fault_storage();
    controller.arm(FaultOperation::CreateOutput, 0, "injected create failure")?;
    let error = match start_with_storage(&path, &storage) {
        Ok(_) => return Err(test_error("create fault unexpectedly started recording")),
        Err(error) => error,
    };
    match &error {
        NativeRecordingError::CreateFile {
            path: failed_path,
            source,
        } => {
            assert_eq!(failed_path, &path);
            assert!(source.to_string().contains("injected create failure"));
        }
        other => {
            return Err(test_error(format!(
                "expected CreateFile error, got {other:?}"
            )));
        }
    }
    assert_eq!(error.kind(), NativeRecordingFailureKind::Io);
    assert!(chain_has_io_message(&error, "injected create failure"));
    assert!(!path.exists());
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}

#[test]
fn startup_marker_begin_fault_preserves_marker_source_and_cleans_output()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("marker-begin-fault.mcap");
    let (storage, controller) = fault_storage();
    controller.arm(
        FaultOperation::BeginMarkers,
        0,
        "injected marker begin failure",
    )?;
    let error = match start_with_storage(&path, &storage) {
        Ok(_) => return Err(test_error("marker fault unexpectedly started recording")),
        Err(error) => error,
    };
    let NativeRecordingError::Marker(marker_error) = &error else {
        return Err(test_error(format!("expected Marker error, got {error:?}")));
    };
    assert!(matches!(marker_error, CompletionMarkerError::Io(_)));
    assert!(chain_has_io_message(
        &error,
        "injected marker begin failure"
    ));
    assert_eq!(error.kind(), NativeRecordingFailureKind::Marker);
    assert!(!path.exists());
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}

#[test]
fn startup_clone_fault_preserves_inspect_file_source_and_cleans_output()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("clone-fault.mcap");
    let (storage, controller) = fault_storage();
    controller.arm(FaultOperation::CloneOutput, 0, "injected clone failure")?;
    let error = match start_with_storage(&path, &storage) {
        Ok(_) => return Err(test_error("clone fault unexpectedly started recording")),
        Err(error) => error,
    };
    match &error {
        NativeRecordingError::InspectFile {
            path: failed_path,
            source,
        } => {
            assert_eq!(failed_path, &path);
            assert!(source.to_string().contains("injected clone failure"));
        }
        other => {
            return Err(test_error(format!(
                "expected InspectFile error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(&error, "injected clone failure"));
    assert!(!path.exists());
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}

#[test]
fn startup_write_fault_preserves_startup_source_chain_and_cleans_output()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("startup-write-fault.mcap");
    let (storage, controller) = fault_storage();
    controller.arm(FaultOperation::Write, 0, "injected startup write failure")?;
    let error = match start_with_storage(&path, &storage) {
        Ok(_) => {
            return Err(test_error(
                "startup write fault unexpectedly started recording",
            ));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingError::Startup {
            source: NativeRecordingStartupError::WriterReported { source, .. },
            ..
        } => {
            assert!(
                matches!(
                    source.as_ref(),
                    NativeRecordingFinalizeError::WriterFailed { .. }
                ),
                "unexpected startup worker source {source:?}"
            );
        }
        other => {
            return Err(test_error(format!(
                "expected Startup writer-reported error, got {other:?}"
            )));
        }
    }
    assert_eq!(error.kind(), NativeRecordingFailureKind::Startup);
    assert!(chain_has_io_message(
        &error,
        "injected startup write failure"
    ));
    assert!(!path.exists());
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}

#[test]
fn failed_start_cleanup_faults_are_aggregated_typed_errors() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cleanup-fault.mcap");
    let (storage, controller) = fault_storage();
    fs::write(&path, b"partial output bytes")?;
    storage.begin_completion_markers(&path)?;
    controller.arm(
        FaultOperation::AbortMarkers,
        0,
        "injected marker abort failure",
    )?;
    controller.arm(FaultOperation::RemoveOutput, 0, "injected remove failure")?;
    controller.arm(
        FaultOperation::OpenDirectory,
        0,
        "injected cleanup directory failure",
    )?;
    let cleanup = match remove_failed_start_with(&path, storage.as_ref()) {
        Ok(()) => return Err(test_error("cleanup faults unexpectedly succeeded")),
        Err(error) => error,
    };
    let IncompleteOutputCleanupError::Multiple { first, additional } = &cleanup else {
        return Err(test_error(format!(
            "expected aggregate cleanup error, got {cleanup:?}"
        )));
    };
    assert!(matches!(
        first.as_ref(),
        IncompleteOutputCleanupError::Marker(CompletionMarkerError::Io(_))
    ));
    assert_eq!(additional.len(), 2);
    let remove = required(additional.first(), "remove output cleanup error")?;
    match remove {
        IncompleteOutputCleanupError::RemoveOutput {
            path: failed_path,
            source,
        } => {
            assert_eq!(failed_path, &path);
            assert!(source.to_string().contains("injected remove failure"));
        }
        other => {
            return Err(test_error(format!(
                "unexpected second cleanup error {other:?}"
            )));
        }
    }
    let sync = required(additional.get(1), "directory sync cleanup error")?;
    match sync {
        IncompleteOutputCleanupError::SyncDirectory { parent, source } => {
            assert_eq!(parent.as_path(), directory.path());
            assert!(
                source
                    .to_string()
                    .contains("injected cleanup directory failure")
            );
        }
        other => {
            return Err(test_error(format!(
                "unexpected third cleanup error {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(
        &cleanup,
        "injected marker abort failure"
    ));
    assert!(path.exists());
    assert!(recording_marker_path(&path).exists());
    discard_incomplete_output(&path)?;
    assert!(!path.exists());
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}

#[test]
fn runtime_write_fault_preserves_writer_source_chain_and_incomplete_markers()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("write-fault.mcap");
    let (storage, controller) = fault_storage();
    let mut recorder = start_with_storage(&path, &storage)?;
    controller.arm(FaultOperation::Write, 0, "injected runtime write failure")?;
    recorder.submit(batch())?;
    let finalization = recorder.finalize();
    let error = match finalization.result {
        Ok(receipt) => {
            return Err(test_error(format!(
                "write fault unexpectedly finalized: {receipt:?}"
            )));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingFinalizeError::WriterFailed { message, source } => {
            assert!(message.contains("native MCAP message write failed"));
            assert!(matches!(
                source.as_ref(),
                NativeRecordingWriterError::WriteMessage { .. }
            ));
        }
        other => {
            return Err(test_error(format!(
                "expected WriterFailed error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(
        &error,
        "injected runtime write failure"
    ));
    assert!(path.is_file());
    assert!(recording_marker_path(&path).is_file());
    assert!(!recovery_marker_path(&path).exists());
    assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
    assert_eq!(finalization.stats.queue_bytes, 0);
    Ok(())
}

#[test]
fn cleanup_flush_fault_preserves_typed_cleanup_error_and_markers() -> Result<(), Box<dyn StdError>>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("flush-fault.mcap");
    let (storage, controller) = fault_storage();
    let mut recorder = start_with_storage(&path, &storage)?;
    recorder.submit(batch())?;
    controller.arm(FaultOperation::Flush, 1, "injected flush failure")?;
    let finalization = recorder.finalize();
    let error = match finalization.result {
        Ok(receipt) => {
            return Err(test_error(format!(
                "flush fault unexpectedly finalized: {receipt:?}"
            )));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingFinalizeError::FinalizationFailed {
            cleanup, source, ..
        } => {
            assert!(source.is_none());
            let flush_error = required(cleanup.flush_error.as_ref(), "flush cleanup error")?;
            assert_eq!(
                flush_error.operation(),
                NativeRecordingCleanupOperation::Flush
            );
            assert!(
                flush_error
                    .io_error()
                    .to_string()
                    .contains("injected flush failure")
            );
        }
        other => {
            return Err(test_error(format!(
                "expected FinalizationFailed error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(&error, "injected flush failure"));
    assert!(path.is_file());
    assert!(recording_marker_path(&path).is_file());
    assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
    Ok(())
}

#[test]
fn cleanup_sync_fault_preserves_typed_cleanup_error_and_markers() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sync-fault.mcap");
    let (storage, controller) = fault_storage();
    let mut recorder = start_with_storage(&path, &storage)?;
    recorder.submit(batch())?;
    controller.arm(FaultOperation::SyncFile, 0, "injected file sync failure")?;
    let error = match recorder.finish() {
        Ok(receipt) => {
            return Err(test_error(format!(
                "sync fault unexpectedly finalized: {receipt:?}"
            )));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingFinalizeError::FinalizationFailed {
            cleanup, source, ..
        } => {
            assert!(source.is_none());
            let sync_error = required(cleanup.sync_error.as_ref(), "sync cleanup error")?;
            assert_eq!(
                sync_error.operation(),
                NativeRecordingCleanupOperation::Sync
            );
            assert!(
                sync_error
                    .io_error()
                    .to_string()
                    .contains("injected file sync failure")
            );
        }
        other => {
            return Err(test_error(format!(
                "expected FinalizationFailed error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(&error, "injected file sync failure"));
    assert!(path.is_file());
    assert!(recording_marker_path(&path).is_file());
    Ok(())
}

#[test]
fn final_inspect_fault_preserves_finalized_size_source_chain() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("inspect-fault.mcap");
    let (storage, controller) = fault_storage();
    let recorder = start_with_storage(&path, &storage)?;
    controller.arm(
        FaultOperation::InspectOutput,
        1,
        "injected final inspect failure",
    )?;
    let error = match recorder.finish() {
        Ok(receipt) => {
            return Err(test_error(format!(
                "inspect fault unexpectedly finalized: {receipt:?}"
            )));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingFinalizeError::WriterFailed { source, .. } => {
            assert!(matches!(
                source.as_ref(),
                NativeRecordingWriterError::FinalizedSize { .. }
            ));
        }
        other => {
            return Err(test_error(format!(
                "expected WriterFailed error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(
        &error,
        "injected final inspect failure"
    ));
    assert!(path.is_file());
    assert!(recording_marker_path(&path).is_file());
    Ok(())
}

#[test]
fn marker_finalization_fault_preserves_completion_marker_source_chain()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("marker-finalize-fault.mcap");
    let (storage, controller) = fault_storage();
    let mut recorder = start_with_storage(&path, &storage)?;
    recorder.submit(batch())?;
    controller.arm(
        FaultOperation::FinishMarkers,
        0,
        "injected marker finalize failure",
    )?;
    let finalization = recorder.finalize();
    let error = match finalization.result {
        Ok(receipt) => {
            return Err(test_error(format!(
                "marker finalize fault unexpectedly finalized: {receipt:?}"
            )));
        }
        Err(error) => error,
    };
    match &error {
        NativeRecordingFinalizeError::WriterFailed { source, .. } => match source.as_ref() {
            NativeRecordingWriterError::CompletionMarker { source } => {
                assert!(matches!(source, CompletionMarkerError::Io(_)));
            }
            other => {
                return Err(test_error(format!("unexpected writer source {other:?}")));
            }
        },
        other => {
            return Err(test_error(format!(
                "expected WriterFailed error, got {other:?}"
            )));
        }
    }
    assert!(chain_has_io_message(
        &error,
        "injected marker finalize failure"
    ));
    assert!(path.is_file());
    assert!(recording_marker_path(&path).is_file());
    assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
    Ok(())
}

#[test]
fn directory_finalization_faults_preserve_typed_io_sources() -> Result<(), Box<dyn StdError>> {
    for (operation, expected_message) in [
        (
            FaultOperation::OpenDirectory,
            "injected directory open failure",
        ),
        (
            FaultOperation::SyncDirectory,
            "injected directory sync failure",
        ),
    ] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("directory-fault.mcap");
        let (storage, controller) = fault_storage();
        let mut recorder = start_with_storage(&path, &storage)?;
        recorder.submit(batch())?;
        controller.arm(operation, 0, expected_message)?;
        let error = match recorder.finish() {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "directory fault {operation:?} unexpectedly finalized: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        match (&error, operation) {
            (
                NativeRecordingFinalizeError::WriterFailed { source, .. },
                FaultOperation::OpenDirectory,
            ) => {
                assert!(matches!(
                    source.as_ref(),
                    NativeRecordingWriterError::OpenDirectory { .. }
                ));
            }
            (
                NativeRecordingFinalizeError::WriterFailed { source, .. },
                FaultOperation::SyncDirectory,
            ) => {
                assert!(matches!(
                    source.as_ref(),
                    NativeRecordingWriterError::SyncDirectory { .. }
                ));
            }
            (other, _) => {
                return Err(test_error(format!(
                    "expected WriterFailed directory error, got {other:?}"
                )));
            }
        }
        assert!(chain_has_io_message(&error, expected_message));
        assert!(path.is_file());
        assert!(recording_marker_path(&path).is_file());
    }
    Ok(())
}

#[test]
fn fault_storage_without_faults_keeps_recording_semantics_and_removes_markers()
-> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("successful-fault-storage.mcap");
    let (storage, _controller) = fault_storage();
    let mut recorder = start_with_storage(&path, &storage)?;
    recorder.submit(batch())?;
    let receipt = recorder.finish()?;
    assert_eq!(receipt.events_written, 2);
    assert_eq!(receipt.triggers_written, 1);
    let bytes = fs::read(&path)?;
    assert_eq!(u64::try_from(bytes.len())?, receipt.bytes_written);
    let summary = required(mcap::Summary::read(&bytes)?, "fault storage MCAP summary")?;
    let stats = required(summary.stats.as_ref(), "fault storage MCAP statistics")?;
    assert!(stats.message_count >= 3);
    assert!(!recording_marker_path(&path).exists());
    assert!(!recovery_marker_path(&path).exists());
    Ok(())
}
