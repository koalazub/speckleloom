use std::{fs::File, io, sync::Arc};

use memmap2::Mmap;

use crate::{NativeReplayError, NativeReplayResult};

#[derive(Clone)]
pub(crate) struct SharedMapping {
    mmap: Arc<Mmap>,
}

impl SharedMapping {
    pub(crate) fn map_checked(file: &File, expected_len: u64) -> NativeReplayResult<Self> {
        let mmap = map_read_only(file)?;
        if mmap.len() as u64 != expected_len {
            return Err(NativeReplayError::InvalidSource(
                "memory-mapped length disagrees with file metadata".to_owned(),
            ));
        }
        Ok(Self {
            mmap: Arc::new(mmap),
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.mmap
    }
}

fn map_read_only(file: &File) -> io::Result<Mmap> {
    unsafe { Mmap::map(file) }
}
