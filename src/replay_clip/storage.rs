use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

pub trait ClipStorageFile: Write + Seek {
    fn sync_file(&mut self) -> io::Result<()>;
}

pub trait ClipStorage {
    type File: ClipStorageFile;

    fn create_new(&self, path: &Path) -> io::Result<Self::File>;
    fn hard_link(&self, source: &Path, destination: &Path) -> io::Result<()>;
    fn rename(&self, source: &Path, destination: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn sync_directory(&self, directory: &Path) -> io::Result<()>;
    fn output_len(&self, path: &Path) -> io::Result<u64>;
    fn source_metadata(&self, path: &Path) -> io::Result<ClipSourceMetadata>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipSourceMetadata {
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_seconds: i64,
    pub modified_nanoseconds: i64,
    pub changed_seconds: i64,
    pub changed_nanoseconds: i64,
}

impl ClipSourceMetadata {
    pub fn from_fs_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size_bytes: metadata.size(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RealClipStorage;

impl ClipStorageFile for File {
    fn sync_file(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

impl ClipStorage for RealClipStorage {
    type File = File;

    fn create_new(&self, path: &Path) -> io::Result<Self::File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    fn hard_link(&self, source: &Path, destination: &Path) -> io::Result<()> {
        fs::hard_link(source, destination)
    }

    fn rename(&self, source: &Path, destination: &Path) -> io::Result<()> {
        fs::rename(source, destination)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn sync_directory(&self, directory: &Path) -> io::Result<()> {
        File::open(directory)?.sync_all()
    }

    fn output_len(&self, path: &Path) -> io::Result<u64> {
        fs::metadata(path).map(|metadata| metadata.len())
    }

    fn source_metadata(&self, path: &Path) -> io::Result<ClipSourceMetadata> {
        fs::metadata(path).map(|metadata| ClipSourceMetadata::from_fs_metadata(&metadata))
    }
}
