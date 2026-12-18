use std::collections::VecDeque;
use std::fmt::{Display, Formatter};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use app_service_core::{
    Settings, SettingsLoadOutcome, SettingsSaveError, SettingsStorage, SettingsStorageError,
    load_settings, save_settings,
};

use super::error::BridgeError;
use super::wake::{WakeNotify, lock_unpoisoned, wait_unpoisoned};

pub const SETTINGS_QUEUE_CAPACITY: usize = 8;
const SETTINGS_COMPLETION_CAPACITY: usize = 16;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn default_settings_path() -> PathBuf {
    let home = match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from("."),
    };
    home.join("Library/Application Support/Prophesee Capture/settings.conf")
}

#[derive(Debug)]
struct StorageFailure {
    operation: &'static str,
    source: io::Error,
    cleanup: Option<io::Error>,
}

impl StorageFailure {
    fn new(operation: &'static str, source: io::Error) -> Self {
        Self {
            operation,
            source,
            cleanup: None,
        }
    }

    fn with_cleanup(mut self, result: io::Result<()>) -> Self {
        if let Err(error) = result
            && self.cleanup.is_none()
        {
            self.cleanup = Some(error);
        }
        self
    }

    fn sync_directory(path: &Path) -> io::Result<()> {
        let parent = match path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => parent,
            None => Path::new("."),
        };
        fs::File::open(parent)?.sync_all()
    }

    fn remove_temporary(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn create_temporary(path: &Path) -> Result<(PathBuf, fs::File), Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)
                .map_err(|source| Self::new("create settings directory", source))?;
        }
        for _ in 0..64 {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => return Ok((temporary, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(Self::new("create temporary settings", source)),
            }
        }
        Err(Self::new(
            "create temporary settings",
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "all temporary settings names are already in use",
            ),
        ))
    }

    fn write_atomic(path: &Path, body: &[u8]) -> Result<(), Self> {
        let (temporary, mut file) = Self::create_temporary(path)?;
        let write_result = file
            .write_all(body)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(source) = write_result {
            return Err(Self::new("write settings", source)
                .with_cleanup(Self::remove_temporary(&temporary))
                .with_cleanup(Self::sync_directory(path)));
        }
        if let Err(source) = fs::rename(&temporary, path) {
            return Err(Self::new("replace settings", source)
                .with_cleanup(Self::remove_temporary(&temporary))
                .with_cleanup(Self::sync_directory(path)));
        }
        if let Err(source) = Self::sync_directory(path) {
            return Err(Self::new("sync settings directory", source));
        }
        Ok(())
    }
}

impl Display for StorageFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Could not {}: {}", self.operation, self.source)?;
        if let Some(cleanup) = &self.cleanup {
            write!(formatter, "; cleanup failed: {cleanup}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StorageFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Clone, Debug)]
pub struct FileSettingsStorage {
    path: PathBuf,
}

impl FileSettingsStorage {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn default_path() -> Self {
        Self::new(default_settings_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SettingsStorage for FileSettingsStorage {
    fn read(&self) -> Result<Option<String>, SettingsStorageError> {
        match fs::read_to_string(&self.path) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SettingsStorageError::read(error)),
        }
    }

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
        StorageFailure::write_atomic(&self.path, content.as_bytes())
            .map_err(SettingsStorageError::write)
    }
}

struct StorageHandle(Arc<dyn SettingsStorage + Send + Sync>);

impl SettingsStorage for StorageHandle {
    fn read(&self) -> Result<Option<String>, SettingsStorageError> {
        self.0.read()
    }

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
        self.0.write_atomic(content)
    }
}

enum SettingsRequest {
    Load {
        generation: u64,
    },
    Save {
        generation: u64,
        settings: Box<Settings>,
    },
}

pub enum SettingsCompletion {
    Loaded {
        generation: u64,
        result: Result<SettingsLoadOutcome, SettingsStorageError>,
    },
    Saved {
        generation: u64,
        result: Result<(), SettingsSaveError>,
    },
}

impl SettingsCompletion {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Loaded { generation, .. } | Self::Saved { generation, .. } => *generation,
        }
    }
}

struct SettingsWorkerState {
    queue: VecDeque<SettingsRequest>,
    completed: VecDeque<SettingsCompletion>,
    next_generation: u64,
    stop: bool,
    revision: u64,
}

struct SettingsWorkerShared {
    state: Mutex<SettingsWorkerState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
    storage: Arc<dyn SettingsStorage + Send + Sync>,
}

pub struct SettingsPersistence {
    shared: Arc<SettingsWorkerShared>,
    worker: Option<JoinHandle<()>>,
}

impl SettingsPersistence {
    pub fn new(storage: Arc<dyn SettingsStorage + Send + Sync>, wake: Arc<WakeNotify>) -> Self {
        Self {
            shared: Arc::new(SettingsWorkerShared {
                state: Mutex::new(SettingsWorkerState {
                    queue: VecDeque::with_capacity(SETTINGS_QUEUE_CAPACITY),
                    completed: VecDeque::with_capacity(SETTINGS_COMPLETION_CAPACITY),
                    next_generation: 1,
                    stop: false,
                    revision: 0,
                }),
                condvar: Condvar::new(),
                wake,
                storage,
            }),
            worker: None,
        }
    }

    pub fn default_storage_wake(wake: Arc<WakeNotify>) -> Self {
        Self::new(Arc::new(FileSettingsStorage::default_path()), wake)
    }

    fn ensure_worker(&mut self) -> Result<(), BridgeError> {
        if self.worker.is_some() {
            return Ok(());
        }
        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("rune-settings-worker".to_owned())
            .spawn(move || run_settings_worker(shared))
            .map_err(|source| BridgeError::SettingsWorker { source })?;
        self.worker = Some(handle);
        Ok(())
    }

    fn next_generation_locked(state: &mut SettingsWorkerState) -> u64 {
        let generation = state.next_generation;
        state.next_generation = state.next_generation.wrapping_add(1).max(1);
        generation
    }

    pub fn request_load(&mut self) -> Result<u64, BridgeError> {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.stop {
                return Err(BridgeError::SettingsClosed);
            }
            if state.queue.len() >= SETTINGS_QUEUE_CAPACITY {
                return Err(BridgeError::SettingsQueueFull);
            }
            let generation = Self::next_generation_locked(&mut state);
            state.queue.push_back(SettingsRequest::Load { generation });
            generation
        };
        self.ensure_worker()?;
        self.shared.condvar.notify_one();
        Ok(generation)
    }

    pub fn request_save(&mut self, settings: Settings) -> Result<u64, BridgeError> {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.stop {
                return Err(BridgeError::SettingsClosed);
            }
            if state.queue.len() >= SETTINGS_QUEUE_CAPACITY {
                return Err(BridgeError::SettingsQueueFull);
            }
            let generation = Self::next_generation_locked(&mut state);
            state.queue.push_back(SettingsRequest::Save {
                generation,
                settings: Box::new(settings),
            });
            generation
        };
        self.ensure_worker()?;
        self.shared.condvar.notify_one();
        Ok(generation)
    }

    pub fn drain_completions(&mut self) -> Vec<SettingsCompletion> {
        let mut state = lock_unpoisoned(&self.shared.state);
        state.completed.drain(..).collect()
    }

    pub fn pending_len(&self) -> usize {
        lock_unpoisoned(&self.shared.state).queue.len()
    }

    pub fn revision(&self) -> u64 {
        lock_unpoisoned(&self.shared.state).revision
    }

    pub fn close(&mut self) {
        let mut state = lock_unpoisoned(&self.shared.state);
        state.stop = true;
        state.queue.clear();
        self.shared.condvar.notify_all();
    }

    #[cfg(test)]
    pub(super) fn wait_for_completions(&self, count: usize, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut state = lock_unpoisoned(&self.shared.state);
        while state.completed.len() < count {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            state = super::wake::wait_timeout_unpoisoned(
                &self.shared.condvar,
                state,
                deadline.saturating_duration_since(now),
            );
        }
        true
    }
}

impl Drop for SettingsPersistence {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_settings_worker(shared: Arc<SettingsWorkerShared>) {
    let handle = StorageHandle(Arc::clone(&shared.storage));
    loop {
        let request = {
            let mut state = lock_unpoisoned(&shared.state);
            loop {
                if state.stop {
                    return;
                }
                if let Some(request) = state.queue.pop_front() {
                    break request;
                }
                state = wait_unpoisoned(&shared.condvar, state);
            }
        };
        let completion = match request {
            SettingsRequest::Load { generation } => {
                let result = load_settings(&handle);
                SettingsCompletion::Loaded { generation, result }
            }
            SettingsRequest::Save {
                generation,
                settings,
            } => {
                let result = save_settings(&handle, settings.as_ref());
                SettingsCompletion::Saved { generation, result }
            }
        };
        {
            let mut state = lock_unpoisoned(&shared.state);
            if state.completed.len() >= SETTINGS_COMPLETION_CAPACITY {
                state.completed.pop_front();
            }
            state.completed.push_back(completion);
            state.revision = state.revision.wrapping_add(1).max(1);
        }
        shared.condvar.notify_all();
        shared.wake.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileSettingsStorage, SettingsCompletion, SettingsPersistence, StorageFailure,
        default_settings_path,
    };
    use crate::rune_app::bridge::wake::WakeNotify;
    use app_service_core::{
        Settings, SettingsError, SettingsSaveError, SettingsStorage, SettingsStorageError,
    };
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Default)]
    struct MemoryStorageInner {
        contents: Option<String>,
        writes: usize,
        fail_read: bool,
        fail_write: bool,
    }

    struct MemoryStorage {
        inner: Arc<Mutex<MemoryStorageInner>>,
    }

    impl SettingsStorage for MemoryStorage {
        fn read(&self) -> Result<Option<String>, SettingsStorageError> {
            let inner = match self.inner.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if inner.fail_read {
                return Err(SettingsStorageError::read(std::io::Error::other(
                    "unreadable",
                )));
            }
            Ok(inner.contents.clone())
        }

        fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
            let mut inner = match self.inner.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if inner.fail_write {
                return Err(SettingsStorageError::write(std::io::Error::other(
                    "disk full",
                )));
            }
            inner.writes += 1;
            inner.contents = Some(content.to_owned());
            Ok(())
        }
    }

    #[test]
    fn persisted_load_and_save_run_off_the_ui_thread_and_report_typed_results() -> Result<(), String>
    {
        let inner = Arc::new(Mutex::new(MemoryStorageInner {
            contents: Some("accumulation_ms=75\n".to_owned()),
            ..Default::default()
        }));
        let storage = Arc::new(MemoryStorage {
            inner: Arc::clone(&inner),
        });
        let wake = Arc::new(WakeNotify::new());
        let mut persistence = SettingsPersistence::new(storage, wake);
        let load_generation = persistence
            .request_load()
            .map_err(|error| error.to_string())?;
        if !persistence.wait_for_completions(1, Duration::from_secs(2)) {
            return Err("settings load completion was not delivered".to_owned());
        }
        let completions = persistence.drain_completions();
        let load = completions.first().ok_or("missing load completion")?;
        assert_eq!(load.generation(), load_generation);
        let mut loaded = match load {
            SettingsCompletion::Loaded {
                result: Ok(outcome),
                ..
            } => outcome.settings.clone(),
            _ => return Err("expected a successful load completion".to_owned()),
        };
        assert_eq!(loaded.accumulation_ms, 75);
        loaded.accumulation_ms = 120;
        let save_generation = persistence
            .request_save(loaded.clone())
            .map_err(|error| error.to_string())?;
        if !persistence.wait_for_completions(1, Duration::from_secs(2)) {
            return Err("settings save completion was not delivered".to_owned());
        }
        let completions = persistence.drain_completions();
        let save = completions.first().ok_or("missing save completion")?;
        assert_eq!(save.generation(), save_generation);
        assert!(matches!(
            save,
            SettingsCompletion::Saved { result: Ok(()), .. }
        ));
        let inner = match inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        assert_eq!(inner.writes, 1);
        assert!(
            inner
                .contents
                .as_deref()
                .is_some_and(|text| text.contains("accumulation_ms=120"))
        );
        Ok(())
    }

    #[test]
    fn invalid_save_and_storage_failures_preserve_typed_sources() -> Result<(), String> {
        let storage = Arc::new(MemoryStorage {
            inner: Arc::new(Mutex::new(MemoryStorageInner {
                fail_write: true,
                fail_read: true,
                ..Default::default()
            })),
        });
        let wake = Arc::new(WakeNotify::new());
        let mut persistence = SettingsPersistence::new(storage, wake);
        persistence
            .request_load()
            .map_err(|error| error.to_string())?;
        if !persistence.wait_for_completions(1, Duration::from_secs(2)) {
            return Err("failed load completion was not delivered".to_owned());
        }
        let completions = persistence.drain_completions();
        let load = completions.first().ok_or("missing failed load")?;
        match load {
            SettingsCompletion::Loaded {
                result: Err(SettingsStorageError::Read { source }),
                ..
            } => {
                assert_eq!(source.to_string(), "unreadable");
            }
            _ => return Err("expected a read storage error".to_owned()),
        }
        let mut invalid = Settings::default();
        invalid.accumulation_ms = 0;
        persistence
            .request_save(invalid)
            .map_err(|error| error.to_string())?;
        if !persistence.wait_for_completions(1, Duration::from_secs(2)) {
            return Err("invalid save completion was not delivered".to_owned());
        }
        let completions = persistence.drain_completions();
        let save = completions.first().ok_or("missing invalid save")?;
        match save {
            SettingsCompletion::Saved {
                result: Err(SettingsSaveError::Invalid(SettingsError::AccumulationOutOfRange(0))),
                ..
            } => {}
            _ => return Err("expected a typed invalid settings save error".to_owned()),
        }
        persistence
            .request_save(Settings::default())
            .map_err(|error| error.to_string())?;
        if !persistence.wait_for_completions(1, Duration::from_secs(2)) {
            return Err("write failure completion was not delivered".to_owned());
        }
        let completions = persistence.drain_completions();
        let save = completions.first().ok_or("missing write failure")?;
        match save {
            SettingsCompletion::Saved {
                result: Err(SettingsSaveError::Storage(SettingsStorageError::Write { source })),
                ..
            } => {
                assert_eq!(source.to_string(), "disk full");
            }
            _ => return Err("expected a typed storage write error".to_owned()),
        }
        Ok(())
    }

    #[test]
    fn settings_path_and_file_write_failure_report_source() {
        let path = default_settings_path();
        assert!(path.ends_with("Library/Application Support/Prophesee Capture/settings.conf"));
        let storage = FileSettingsStorage::new(path);
        assert_eq!(
            storage.path().file_name().and_then(|name| name.to_str()),
            Some("settings.conf")
        );
        let failure = StorageFailure::new("sync", std::io::Error::other("busy"));
        assert!(failure.to_string().contains("sync"));
        assert!(std::error::Error::source(&failure).is_some());
    }
}
