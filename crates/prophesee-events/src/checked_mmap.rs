use std::{fs::File, io, path::Path};

use memmap2::Mmap;

pub(crate) struct CheckedMmap {
    pub(crate) map: Mmap,
    pub(crate) file_bytes: u64,
}

pub(crate) enum CheckedMmapError {
    Inspect(io::Error),
    Open(io::Error),
    Map(io::Error),
    LengthMismatch,
}

pub(crate) fn map_file(path: &Path) -> Result<CheckedMmap, CheckedMmapError> {
    let metadata = std::fs::metadata(path).map_err(CheckedMmapError::Inspect)?;
    if !metadata.is_file() {
        return Err(CheckedMmapError::LengthMismatch);
    }
    let file = File::open(path).map_err(CheckedMmapError::Open)?;
    let open_metadata = file.metadata().map_err(CheckedMmapError::Inspect)?;
    if !open_metadata.is_file() || open_metadata.len() != metadata.len() {
        return Err(CheckedMmapError::LengthMismatch);
    }
    let map = unsafe { Mmap::map(&file) }.map_err(CheckedMmapError::Map)?;
    if map.len() as u64 != open_metadata.len() {
        return Err(CheckedMmapError::LengthMismatch);
    }
    Ok(CheckedMmap {
        map,
        file_bytes: open_metadata.len(),
    })
}
