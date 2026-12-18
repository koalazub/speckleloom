use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::format::{
    Evt3InitialState, RawEvt3Spec, SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};

use super::{
    RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Writer, create_with_sink_factory,
    worker::EvidenceSink,
};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "native-raw-evt3-writer-{}-{unique}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "failed to remove test directory {}: {error}",
                self.0.display()
            ),
        }
    }
}

fn spec() -> Result<RawEvt3Spec, Box<dyn std::error::Error>> {
    let source = SourceIdentity::new(
        SourceKind::Camera,
        SourceModel::PropheseeEvk4,
        "EVK4",
        "serial",
    )?;
    Ok(RawEvt3Spec::new(
        source,
        SensorGeometry::new(1280, 720)?,
        1_700_000_000_000_000_000,
        [0x22; 16],
    ))
}

struct FailingPreambleSink {
    file: File,
    fail_write: bool,
    fail_sync: bool,
}

impl EvidenceSink for FailingPreambleSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.fail_write {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "injected preamble write failure",
            ));
        }
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        if self.fail_sync {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "injected preamble sync failure",
            ));
        }
        self.file.sync_all()
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

#[test]
fn create_removes_partial_container_when_preamble_write_or_sync_fails(
) -> Result<(), Box<dyn std::error::Error>> {
    for (name, fail_write, fail_sync, expected_message) in [
        ("write", true, false, "injected preamble write failure"),
        ("sync", false, true, "injected preamble sync failure"),
    ] {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{name}.evt3"));
        let error = match create_with_sink_factory(
            &path,
            spec()?,
            RawEvt3PoolConfig::default(),
            move |file| {
                Box::new(FailingPreambleSink {
                    file,
                    fail_write,
                    fail_sync,
                })
            },
        ) {
            Ok(_) => {
                return Err(io::Error::other(format!("{name} failure must fail create")).into());
            }
            Err(error) => error,
        };
        assert!(
            matches!(
                &error,
                crate::RawEvt3Error::Io(source) if source.to_string().contains(expected_message)
            ),
            "{name}: {error}"
        );
        assert!(!path.exists(), "{name}: partial container must be removed");
    }
    Ok(())
}

#[test]
fn create_preserves_pre_existing_container_when_open_is_refused(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("existing.evt3");
    fs::write(&path, b"existing evidence")?;
    let factory_calls = Arc::new(AtomicU64::new(0));
    let calls = Arc::clone(&factory_calls);
    let error = match create_with_sink_factory(
        &path,
        spec()?,
        RawEvt3PoolConfig::default(),
        move |file| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::new(FailingPreambleSink {
                file,
                fail_write: true,
                fail_sync: true,
            })
        },
    ) {
        Ok(_) => return Err(io::Error::other("existing container must be refused").into()),
        Err(error) => error,
    };
    assert_eq!(
        factory_calls.load(Ordering::SeqCst),
        0,
        "existing path must never reach the sink factory"
    );
    assert!(matches!(error, crate::RawEvt3Error::AlreadyExists(_)));
    assert_eq!(fs::read(&path)?, b"existing evidence");
    drop(OpenOptions::new().write(true).open(&path)?);
    Ok(())
}

struct GatedPreambleSink {
    file: File,
    entered: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
    records: Arc<AtomicU64>,
}

impl GatedPreambleSink {
    fn new(
        file: File,
        entered: Arc<(Mutex<bool>, Condvar)>,
        release: Arc<(Mutex<bool>, Condvar)>,
        records: Arc<AtomicU64>,
    ) -> Self {
        Self {
            file,
            entered,
            release,
            records,
        }
    }
}

impl EvidenceSink for GatedPreambleSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.records.fetch_add(1, Ordering::SeqCst) == 0 {
            let (entered_lock, entered_signal) = &*self.entered;
            match entered_lock.lock() {
                Ok(mut entered) => *entered = true,
                Err(_) => return Err(io::Error::other("test mutex poisoned")),
            }
            entered_signal.notify_all();
            let (release_lock, release_signal) = &*self.release;
            let mut released = match release_lock.lock() {
                Ok(released) => released,
                Err(_) => return Err(io::Error::other("test mutex poisoned")),
            };
            while !*released {
                released = match release_signal.wait(released) {
                    Ok(released) => released,
                    Err(_) => return Err(io::Error::other("test mutex poisoned")),
                };
            }
        }
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

fn wait_for_flag(
    flag: &Arc<(Mutex<bool>, Condvar)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (lock, signal) = &**flag;
    let guard = match lock.lock() {
        Ok(guard) => guard,
        Err(_) => return Err("test mutex poisoned".into()),
    };
    let (guard, _) =
        match signal.wait_timeout_while(guard, Duration::from_secs(5), |entered| !*entered) {
            Ok(result) => result,
            Err(_) => return Err("test mutex poisoned".into()),
        };
    assert!(*guard, "expected sink operation to start");
    Ok(())
}

#[test]
fn prepared_writer_start_returns_before_preamble_io_and_accepts_blocks(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("deferred-preamble.evt3");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let records = Arc::new(AtomicU64::new(0));
    let sink = GatedPreambleSink::new(
        file,
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&records),
    );
    let prepared = RawEvt3Writer::prepare_with_sink_for_test(
        spec()?,
        RawEvt3PoolConfig::default(),
        Box::new(sink),
    )?;
    let started = Instant::now();
    let writer = prepared.start(None, None)?;
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "start blocked on preamble I/O"
    );
    wait_for_flag(&entered)?;
    writer.admit_block(
        super::HostReceipt {
            unix_ns: 1_700_000_001_000_000_000,
            monotonic_ns: 1_000_000,
        },
        &[0x11, 0x22, 0x33, 0x44],
    )?;
    writer.admit_block(
        super::HostReceipt {
            unix_ns: 1_700_000_001_000_100_000,
            monotonic_ns: 2_000_000,
        },
        &[0x55, 0x66],
    )?;
    assert_eq!(writer.stats()?.ready_blocks, 2);
    {
        let (lock, signal) = &*release;
        match lock.lock() {
            Ok(mut released) => *released = true,
            Err(_) => return Err("test mutex poisoned".into()),
        }
        signal.notify_all();
    }
    writer.wait_ready()?;
    let receipt = writer.finish();
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    assert_eq!(receipt.blocks_accepted, 2);
    assert_eq!(receipt.blocks_written, 2);
    assert_eq!(records.load(Ordering::SeqCst), 4);
    let recovered = crate::RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 2);
    let first = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected the first recovered block"))?;
    let second = recovered
        .blocks
        .get(1)
        .ok_or_else(|| io::Error::other("expected the second recovered block"))?;
    assert_eq!(first.payload, vec![0x11, 0x22, 0x33, 0x44]);
    assert_eq!(second.payload, vec![0x55, 0x66]);
    Ok(())
}

#[test]
fn prepared_writer_failure_and_unstarted_drop_remove_partial_container(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let unstarted = directory.path().join("unstarted.evt3");
    let prepared =
        RawEvt3Writer::prepare(&unstarted, spec()?, RawEvt3PoolConfig::default())?;
    assert!(unstarted.exists());
    drop(prepared);
    assert!(!unstarted.exists());

    let invalid = directory.path().join("invalid-start.evt3");
    let prepared = RawEvt3Writer::prepare(&invalid, spec()?, RawEvt3PoolConfig::default())?;
    let state = Evt3InitialState {
        sensor_time_us: 1,
        overflows: 0,
        previous_msb_t: 5_000,
        previous_lsb_t: 0,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    let error = match prepared.start(None, Some(state)) {
        Ok(_) => return Err(io::Error::other("invalid initial state must be refused").into()),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        crate::RawEvt3Error::InvalidTimestampState(
            crate::Evt3TimestampStateError::TimestampFieldsOutOfRange
        )
    ));
    assert!(!invalid.exists());
    Ok(())
}

struct RecordingSink {
    file: File,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl RecordingSink {
    fn record(&self, event: &'static str) -> io::Result<()> {
        let mut events = match self.events.lock() {
            Ok(events) => events,
            Err(_) => return Err(io::Error::other("test mutex poisoned")),
        };
        events.push(event);
        Ok(())
    }
}

impl EvidenceSink for RecordingSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.record("write")?;
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.record("sync_all")?;
        self.file.sync_all()
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        self.record("sync_directory")?;
        Ok(())
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        self.record("truncate_tail")?;
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

#[test]
fn create_and_finish_sync_file_content_before_parent_directory(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("ordered.evt3");
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&events);
    let writer = create_with_sink_factory(
        &path,
        spec()?,
        RawEvt3PoolConfig::default(),
        move |file| {
            Box::new(RecordingSink {
                file,
                events: sink_events,
            })
        },
    )?;
    writer.admit_block(
        super::HostReceipt {
            unix_ns: 1_700_000_001_000_000_000,
            monotonic_ns: 1_000_000,
        },
        &[0x11, 0x22],
    )?;
    let receipt = writer.finish();
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    let recorded = match events.lock() {
        Ok(events) => events.clone(),
        Err(_) => return Err("test mutex poisoned".into()),
    };
    assert_eq!(
        recorded,
        vec![
            "write",
            "sync_all",
            "sync_directory",
            "write",
            "sync_all",
            "write",
            "sync_all",
            "sync_directory",
        ]
    );
    assert!(path.is_file());
    let recovered = crate::RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    Ok(())
}

struct FailingDirectorySink {
    file: File,
    directory_calls: usize,
    fail_on_directory_call: usize,
}

impl EvidenceSink for FailingDirectorySink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        self.directory_calls += 1;
        if self.directory_calls == self.fail_on_directory_call {
            return Err(io::Error::other(
                "injected directory sync failure for the raw container sink",
            ));
        }
        Ok(())
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

#[test]
fn startup_directory_sync_failure_removes_partial_container(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("startup-directory-failure.evt3");
    let error = match create_with_sink_factory(
        &path,
        spec()?,
        RawEvt3PoolConfig::default(),
        |file| {
            Box::new(FailingDirectorySink {
                file,
                directory_calls: 0,
                fail_on_directory_call: 1,
            })
        },
    ) {
        Ok(_) => {
            return Err(
                io::Error::other("startup directory sync failure must fail create").into(),
            );
        }
        Err(error) => error,
    };
    assert!(
        matches!(
            &error,
            crate::RawEvt3Error::Io(source)
                if source.to_string().contains("injected directory sync failure")
        ),
        "{error}"
    );
    assert!(!path.exists());
    Ok(())
}

#[test]
fn finalization_directory_sync_failure_latches_incomplete_without_completion_marker(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("final-directory-failure.evt3");
    let writer = create_with_sink_factory(
        &path,
        spec()?,
        RawEvt3PoolConfig::default(),
        |file| {
            Box::new(FailingDirectorySink {
                file,
                directory_calls: 0,
                fail_on_directory_call: 2,
            })
        },
    )?;
    writer.admit_block(
        super::HostReceipt {
            unix_ns: 1_700_000_001_000_000_000,
            monotonic_ns: 1_000_000,
        },
        &[0x11, 0x22],
    )?;
    let receipt = writer.finish();
    match receipt.outcome {
        RawEvt3Outcome::Incomplete(crate::IncompleteReason::SinkFailure {
            operation,
            message,
            source,
        }) => {
            assert_eq!(operation, "sync_directory");
            assert_eq!(source.kind(), io::ErrorKind::Other);
            assert_eq!(source.message(), message.as_str());
            assert!(message.contains("injected directory sync failure"));
        }
        other => {
            return Err(io::Error::other(format!(
                "unexpected finalization outcome: {other:?}"
            ))
            .into());
        }
    }
    let recovered = crate::RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    assert!(matches!(
        recovered.outcome,
        crate::RecoveryOutcome::Incomplete(crate::RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn prepare_syncs_parent_directory_and_drop_cleanup_removes_container(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("prepared-sync.evt3");
    let prepared = RawEvt3Writer::prepare(&path, spec()?, RawEvt3PoolConfig::default())?;
    assert!(path.is_file());
    drop(prepared);
    assert!(!path.exists());
    Ok(())
}
