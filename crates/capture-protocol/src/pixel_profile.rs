use std::{
    num::TryFromIntError,
    time::Duration,
};

use flatbuffers::{FlatBufferBuilder, WIPOffset};
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, PixelMaskEncoding,
    PixelMaskProfile, PixelMaskProfileError,
};

use crate::{UnknownWireEnum, wire};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelProfileState {
    Legacy,
    Unsupported {
        mask: PixelMaskProfile,
        detection: HotPixelDetectionProfile,
    },
    Active(HotPixelProfile),
}

impl HotPixelProfileState {
    pub const fn is_legacy(self) -> bool {
        matches!(self, Self::Legacy)
    }

    pub const fn mask_profile(self) -> Option<PixelMaskProfile> {
        match self {
            Self::Legacy => None,
            Self::Unsupported { mask, .. } => Some(mask),
            Self::Active(profile) => Some(profile.mask),
        }
    }

    pub const fn active(self) -> Option<HotPixelProfile> {
        match self {
            Self::Active(profile) => Some(profile),
            Self::Legacy | Self::Unsupported { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PixelProfileError {
    #[error("pixel mask and detection profiles must be paired")]
    UnpairedProfiles,
    #[error("unknown pixel-mask support: {0}")]
    UnknownSupport(UnknownWireEnum),
    #[error("unknown pixel-mask encoding: {0}")]
    UnknownEncoding(UnknownWireEnum),
    #[error("pixel-mask index offset must be zero for this encoding")]
    UnexpectedIndexOffset,
    #[error("pixel-mask support disagrees with its encoding")]
    SupportEncodingMismatch,
    #[error("invalid pixel-mask profile: {0}")]
    InvalidMaskProfile(#[from] PixelMaskProfileError),
    #[error("invalid hot-pixel detection profile: {0}")]
    InvalidDetectionProfile(#[from] HotPixelDetectionProfileError),
    #[error("pixel-mask entry count exceeds usize: {source}")]
    EntryCountOverflow {
        #[source]
        source: TryFromIntError,
    },
    #[error("pixel-mask word count exceeds usize: {source}")]
    WordCountOverflow {
        #[source]
        source: TryFromIntError,
    },
    #[error("hot-pixel candidate limit exceeds usize: {source}")]
    CandidateLimitOverflow {
        #[source]
        source: TryFromIntError,
    },
    #[error("hot-pixel baseline window exceeds uint64 microseconds: {source}")]
    BaselineWindowOverflow {
        #[source]
        source: TryFromIntError,
    },
    #[error("legacy hot-pixel profile cannot be encoded")]
    LegacyStateCannotBeEncoded,
    #[error("unsupported hot-pixel mask state cannot be encoded")]
    UnsupportedMaskState,
}

pub(crate) fn decode_profile_state(
    mask: Option<wire::PixelMaskProfile<'_>>,
    detection: Option<wire::HotPixelDetectionProfile<'_>>,
) -> Result<HotPixelProfileState, PixelProfileError> {
    let (mask, detection) = match (mask, detection) {
        (None, None) => return Ok(HotPixelProfileState::Legacy),
        (Some(mask), Some(detection)) => (mask, detection),
        _ => return Err(PixelProfileError::UnpairedProfiles),
    };
    let encoding_kind = wire::PixelMaskEncodingKind::try_from(mask.encoding())
        .map_err(PixelProfileError::UnknownEncoding)?;
    let encoding = match encoding_kind {
        wire::PixelMaskEncodingKind::Unsupported => {
            if mask.index_offset() != 0 {
                return Err(PixelProfileError::UnexpectedIndexOffset);
            }
            PixelMaskEncoding::Unsupported
        }
        wire::PixelMaskEncodingKind::RowMajorCode => PixelMaskEncoding::RowMajorCode {
            index_offset: mask.index_offset(),
        },
        wire::PixelMaskEncodingKind::PackedCoordinateList => {
            if mask.index_offset() != 0 {
                return Err(PixelProfileError::UnexpectedIndexOffset);
            }
            PixelMaskEncoding::PackedCoordinateList
        }
        wire::PixelMaskEncodingKind::Bitmap => {
            if mask.index_offset() != 0 {
                return Err(PixelProfileError::UnexpectedIndexOffset);
            }
            PixelMaskEncoding::Bitmap
        }
    };
    let mask_profile = PixelMaskProfile {
        sensor_width: mask.width(),
        sensor_height: mask.height(),
        maximum_entries: usize::try_from(mask.maximum_entries())
            .map_err(|source| PixelProfileError::EntryCountOverflow { source })?,
        code_bits: mask.code_bits(),
        word_count: usize::try_from(mask.word_count())
            .map_err(|source| PixelProfileError::WordCountOverflow { source })?,
        word_bits: mask.word_bits(),
        encoding,
    };
    let support_kind = wire::PixelMaskSupport::try_from(mask.support())
        .map_err(PixelProfileError::UnknownSupport)?;
    let supported = match support_kind {
        wire::PixelMaskSupport::Supported => true,
        wire::PixelMaskSupport::Unsupported => false,
    };
    if supported != mask_profile.support().is_supported() {
        return Err(PixelProfileError::SupportEncodingMismatch);
    }
    let detection_profile = HotPixelDetectionProfile {
        median_multiplier: detection.median_multiplier(),
        minimum_events: detection.minimum_events(),
        candidate_limit: usize::try_from(detection.candidate_limit())
            .map_err(|source| PixelProfileError::CandidateLimitOverflow { source })?,
        baseline_window: Duration::from_micros(detection.baseline_window_us()),
    };
    detection_profile.validate()?;
    if supported {
        mask_profile.validate()?;
        Ok(HotPixelProfileState::Active(HotPixelProfile {
            mask: mask_profile,
            detection: detection_profile,
        }))
    } else {
        Ok(HotPixelProfileState::Unsupported {
            mask: mask_profile,
            detection: detection_profile,
        })
    }
}

fn encoding_kind(encoding: PixelMaskEncoding) -> (wire::PixelMaskEncodingKind, u32) {
    match encoding {
        PixelMaskEncoding::Unsupported => (wire::PixelMaskEncodingKind::Unsupported, 0),
        PixelMaskEncoding::RowMajorCode { index_offset } => {
            (wire::PixelMaskEncodingKind::RowMajorCode, index_offset)
        }
        PixelMaskEncoding::PackedCoordinateList => {
            (wire::PixelMaskEncodingKind::PackedCoordinateList, 0)
        }
        PixelMaskEncoding::Bitmap => (wire::PixelMaskEncodingKind::Bitmap, 0),
    }
}

pub(crate) fn validate_profile_state(
    state: HotPixelProfileState,
    allow_legacy: bool,
) -> Result<(), PixelProfileError> {
    match state {
        HotPixelProfileState::Legacy if allow_legacy => Ok(()),
        HotPixelProfileState::Legacy => Err(PixelProfileError::LegacyStateCannotBeEncoded),
        HotPixelProfileState::Active(profile) => {
            profile.mask.validate()?;
            profile.detection.validate()?;
            Ok(())
        }
        HotPixelProfileState::Unsupported { mask, detection } => {
            if mask.support().is_supported()
                || !matches!(mask.encoding, PixelMaskEncoding::Unsupported)
            {
                return Err(PixelProfileError::UnsupportedMaskState);
            }
            detection.validate()?;
            Ok(())
        }
    }
}

pub(crate) fn validate_encoded_profile_state(
    state: HotPixelProfileState,
) -> Result<(), PixelProfileError> {
    validate_profile_state(state, false)
}

fn build_mask_profile<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    profile: PixelMaskProfile,
) -> Result<WIPOffset<wire::PixelMaskProfile<'a>>, PixelProfileError> {
    let maximum_entries = u32::try_from(profile.maximum_entries)
        .map_err(|source| PixelProfileError::EntryCountOverflow { source })?;
    let word_count = u32::try_from(profile.word_count)
        .map_err(|source| PixelProfileError::WordCountOverflow { source })?;
    let (encoding, index_offset) = encoding_kind(profile.encoding);
    let support = match profile.support() {
        native_stream_types::PixelMaskSupport::Supported => wire::PixelMaskSupport::Supported,
        native_stream_types::PixelMaskSupport::Unsupported => wire::PixelMaskSupport::Unsupported,
    };
    Ok(wire::PixelMaskProfile::create(
        builder,
        &wire::PixelMaskProfileArgs {
            support: support.into(),
            width: profile.sensor_width,
            height: profile.sensor_height,
            maximum_entries,
            code_bits: profile.code_bits,
            word_count,
            word_bits: profile.word_bits,
            encoding: encoding.into(),
            index_offset,
        },
    ))
}

fn build_detection_profile<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    profile: HotPixelDetectionProfile,
) -> Result<WIPOffset<wire::HotPixelDetectionProfile<'a>>, PixelProfileError> {
    profile.validate()?;
    let baseline_window_us = u64::try_from(profile.baseline_window.as_micros())
        .map_err(|source| PixelProfileError::BaselineWindowOverflow { source })?;
    if baseline_window_us == 0 {
        return Err(HotPixelDetectionProfileError::BaselineWindow.into());
    }
    let candidate_limit = u32::try_from(profile.candidate_limit)
        .map_err(|source| PixelProfileError::CandidateLimitOverflow { source })?;
    Ok(wire::HotPixelDetectionProfile::create(
        builder,
        &wire::HotPixelDetectionProfileArgs {
            median_multiplier: profile.median_multiplier,
            minimum_events: profile.minimum_events,
            candidate_limit,
            baseline_window_us,
        },
    ))
}

pub(crate) fn build_profile_tables<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    state: HotPixelProfileState,
) -> Result<
    (
        WIPOffset<wire::PixelMaskProfile<'a>>,
        WIPOffset<wire::HotPixelDetectionProfile<'a>>,
    ),
    PixelProfileError,
> {
    validate_encoded_profile_state(state)?;
    let (mask, detection) = match state {
        HotPixelProfileState::Legacy => return Err(PixelProfileError::LegacyStateCannotBeEncoded),
        HotPixelProfileState::Unsupported { mask, detection } => (mask, detection),
        HotPixelProfileState::Active(profile) => (profile.mask, profile.detection),
    };
    Ok((
        build_mask_profile(builder, mask)?,
        build_detection_profile(builder, detection)?,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PixelMaskEntryError {
    #[error("pixel mask has {actual} words, expected {expected}")]
    WordCount { expected: usize, actual: usize },
    #[error("pixel mask support is unsupported")]
    UnsupportedSupport,
    #[error("pixel mask profile is invalid: {0}")]
    InvalidProfile(#[source] PixelMaskProfileError),
    #[error("pixel mask entry at slot {slot} is unreadable")]
    UnreadableEntry { slot: usize },
    #[error("pixel mask entry at slot {slot} encodes {code} outside sensor geometry")]
    EntryBeyondGeometry { slot: usize, code: u64 },
    #[error("bitmap pixel mask tail slot {slot} is occupied")]
    BitmapTailOccupied { slot: usize },
}

pub(crate) fn validate_mask_entries(
    profile: PixelMaskProfile,
    mask: &[u64],
) -> Result<(), PixelMaskEntryError> {
    if mask.len() != profile.word_count {
        return Err(PixelMaskEntryError::WordCount {
            expected: profile.word_count,
            actual: mask.len(),
        });
    }
    if !profile.support().is_supported() {
        return Err(PixelMaskEntryError::UnsupportedSupport);
    }
    let geometry = match profile.sensor_geometry() {
        Ok(geometry) => geometry,
        Err(source) => return Err(PixelMaskEntryError::InvalidProfile(source)),
    };
    let pixels = geometry.pixel_count();
    for slot in 0..profile.maximum_entries {
        let code = profile
            .read_entry(mask, slot)
            .ok_or(PixelMaskEntryError::UnreadableEntry { slot })?;
        match profile.encoding {
            PixelMaskEncoding::Bitmap => {
                if (slot as u64) < pixels {
                    continue;
                }
                if code != 0 {
                    return Err(PixelMaskEntryError::BitmapTailOccupied { slot });
                }
            }
            PixelMaskEncoding::RowMajorCode { .. } | PixelMaskEncoding::PackedCoordinateList => {
                if code != 0 && profile.pixel_from_code(code).is_none() {
                    return Err(PixelMaskEntryError::EntryBeyondGeometry { slot, code });
                }
            }
            PixelMaskEncoding::Unsupported => {
                return Err(PixelMaskEntryError::UnsupportedSupport);
            }
        }
    }
    Ok(())
}
