use std::{
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::Path,
};

use crate::completion_marker::{self, CompletionMarkerError};

pub(crate) struct RecordingFile {
    handle: Box<dyn RecordingFileHandle>,
}

impl RecordingFile {
    pub(crate) fn new(handle: Box<dyn RecordingFileHandle>) -> Self {
        Self { handle }
    }

    pub(crate) fn sync_all(&mut self) -> io::Result<()> {
        self.handle.sync_all()
    }

    pub(crate) fn metadata_len(&self) -> io::Result<u64> {
        self.handle.metadata_len()
    }

    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        self.handle.try_clone().map(Self::new)
    }
}

impl Write for RecordingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.handle.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.handle.flush()
    }
}

impl Seek for RecordingFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.handle.seek(position)
    }
}

pub(crate) trait RecordingFileHandle: Write + Seek + Send {
    fn sync_all(&mut self) -> io::Result<()>;
    fn metadata_len(&self) -> io::Result<u64>;
    fn try_clone(&self) -> io::Result<Box<dyn RecordingFileHandle>>;
}

pub(crate) trait RecordingDirectory: Send {
    fn sync_all(&self) -> io::Result<()>;
}

pub(crate) trait RecordingStorage: Send + Sync + 'static {
    fn create_output(&self, path: &Path) -> io::Result<RecordingFile>;
    fn open_directory(&self, path: &Path) -> io::Result<Box<dyn RecordingDirectory>>;
    fn begin_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError>;
    fn finish_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError>;
    fn abort_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError>;
    fn remove_output(&self, path: &Path) -> io::Result<()>;
}

pub(crate) struct RealRecordingStorage;

impl RealRecordingStorage {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl RecordingStorage for RealRecordingStorage {
    fn create_output(&self, path: &Path) -> io::Result<RecordingFile> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|file| RecordingFile::new(Box::new(RealRecordingFile { file })))
    }

    fn open_directory(&self, path: &Path) -> io::Result<Box<dyn RecordingDirectory>> {
        File::open(path)
            .map(|file| Box::new(RealRecordingDirectory { file }) as Box<dyn RecordingDirectory>)
    }

    fn begin_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        completion_marker::begin_after_exclusive_create(path)
    }

    fn finish_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        completion_marker::finish_after_file_and_directory_sync(path)
    }

    fn abort_completion_markers(&self, path: &Path) -> Result<(), CompletionMarkerError> {
        completion_marker::abort_failed_start(path)
    }

    fn remove_output(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }
}

struct RealRecordingFile {
    file: File,
}

impl Write for RealRecordingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for RealRecordingFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

impl RecordingFileHandle for RealRecordingFile {
    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn metadata_len(&self) -> io::Result<u64> {
        self.file.metadata().map(|metadata| metadata.len())
    }

    fn try_clone(&self) -> io::Result<Box<dyn RecordingFileHandle>> {
        self.file
            .try_clone()
            .map(|file| Box::new(RealRecordingFile { file }) as Box<dyn RecordingFileHandle>)
    }
}

struct RealRecordingDirectory {
    file: File,
}

impl RecordingDirectory for RealRecordingDirectory {
    fn sync_all(&self) -> io::Result<()> {
        self.file.sync_all()
    }
}
