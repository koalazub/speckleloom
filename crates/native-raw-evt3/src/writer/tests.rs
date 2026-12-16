use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::format::{RawEvt3Spec, SensorGeometry, SourceIdentity, SourceKind, SourceModel};

use super::{RawEvt3PoolConfig, create_with_sink_factory, worker::EvidenceSink};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "native-raw-evt3-writer-{}-{unique}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spec() -> RawEvt3Spec {
    let source = SourceIdentity::new(
        SourceKind::Camera,
        SourceModel::PropheseeEvk4,
        "EVK4",
        "serial",
    )
    .unwrap();
    RawEvt3Spec::new(
        source,
        SensorGeometry::new(1280, 720).unwrap(),
        1_700_000_000_000_000_000,
        [0x22; 16],
    )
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
fn create_removes_partial_container_when_preamble_write_or_sync_fails() {
    for (name, fail_write, fail_sync, expected_message) in [
        ("write", true, false, "injected preamble write failure"),
        ("sync", false, true, "injected preamble sync failure"),
    ] {
        let directory = TestDirectory::new();
        let path = directory.path().join(format!("{name}.evt3"));
        let error = match create_with_sink_factory(
            &path,
            &spec(),
            RawEvt3PoolConfig::default(),
            move |file| {
                Box::new(FailingPreambleSink {
                    file,
                    fail_write,
                    fail_sync,
                })
            },
        ) {
            Ok(_) => panic!("{name} failure must fail create"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(expected_message),
            "{name}: {error}"
        );
        assert!(!path.exists(), "{name}: partial container must be removed");
    }
}

#[test]
fn create_preserves_pre_existing_container_when_open_is_refused() {
    let directory = TestDirectory::new();
    let path = directory.path().join("existing.evt3");
    fs::write(&path, b"existing evidence").unwrap();
    let error = create_with_sink_factory(&path, &spec(), RawEvt3PoolConfig::default(), |_| {
        panic!("existing path must never reach the sink factory")
    })
    .err()
    .expect("existing container must be refused");
    assert!(matches!(error, crate::RawEvt3Error::AlreadyExists(_)));
    assert_eq!(fs::read(&path).unwrap(), b"existing evidence");
    assert!(OpenOptions::new().write(true).open(&path).is_ok());
}
