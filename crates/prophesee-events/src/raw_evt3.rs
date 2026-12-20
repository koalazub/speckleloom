mod checkpoint;
mod decode;
mod derive;
mod rates;
mod seek;
mod sidecar;
mod source;

pub use checkpoint::{
    CheckpointBinding, CheckpointError, CheckpointIndex, Evt3Checkpoint, Evt3State,
};
pub use decode::{
    BlockDecodeSummary, DEFAULT_CHECKPOINT_INTERVAL_BLOCKS, DecodeDiscontinuity, EVT3_WORD_BYTES,
    Evt3DecodeError, Evt3Decoder, SensorClockSeed,
};
pub use derive::{
    DERIVATION_VERSION, DerivationError, DerivationOptions, OutputReservationError,
    RawDerivationReport, derivation_cache_fingerprint, derive_raw_evt3_container,
    derive_raw_evt3_container_with_piezo, derive_raw_evt3_container_with_spools,
    derived_output_is_published, incomplete_marker_path,
};
pub use seek::{
    DecodedEvt3Block, RawSeekError, TailSeekReport, seek_evt3_tail, seek_raw_evt3_tail,
    sequential_tail_digest,
};
pub use sidecar::{
    CHECKPOINT_SIDECAR_SUFFIX, CheckpointSidecarError, checkpoint_sidecar_path,
    read_checkpoint_sidecar, write_checkpoint_sidecar,
};
pub use source::{RawBlock, RawEvt3ReadError, RawEvt3Recording, source_sha256_hex};
