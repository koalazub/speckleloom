use std::{
    error::Error,
    fmt::{Display, Formatter},
    time::Duration,
};

use crate::geometry::{
    EVK4_SENSOR_HEIGHT_PX, EVK4_SENSOR_WIDTH_PX, PREVIEW_SENSOR_BOUNDS, SensorGeometry,
    SensorGeometryError,
};

pub const EVK4_PIXEL_MASK_PROFILE: PixelMaskProfile = PixelMaskProfile {
    sensor_width: EVK4_SENSOR_WIDTH_PX,
    sensor_height: EVK4_SENSOR_HEIGHT_PX,
    maximum_entries: 64,
    code_bits: 21,
    word_count: PixelMaskProfile::required_word_count(64, 21, 64),
    word_bits: 64,
    encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
};
pub const EVK4_PIXEL_MASK_WORDS: usize = EVK4_PIXEL_MASK_PROFILE.word_count;

pub const EVK4_HOT_PIXEL_DETECTION_PROFILE: HotPixelDetectionProfile = HotPixelDetectionProfile {
    median_multiplier: 100,
    minimum_events: 1,
    candidate_limit: 64,
    baseline_window: Duration::from_secs(10),
};

pub const EVK4_HOT_PIXEL_PROFILE: HotPixelProfile = HotPixelProfile {
    mask: EVK4_PIXEL_MASK_PROFILE,
    detection: EVK4_HOT_PIXEL_DETECTION_PROFILE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelMaskSupport {
    Supported,
    Unsupported,
}

impl PixelMaskSupport {
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelMaskEncoding {
    RowMajorCode { index_offset: u32 },
    PackedCoordinateList,
    Bitmap,
    Unsupported,
}

impl PixelMaskEncoding {
    pub const fn name(self) -> &'static str {
        match self {
            Self::RowMajorCode { .. } => "row_major_code",
            Self::PackedCoordinateList => "packed_coordinate_list",
            Self::Bitmap => "bitmap",
            Self::Unsupported => "unsupported",
        }
    }

    pub const fn support(self) -> PixelMaskSupport {
        match self {
            Self::Unsupported => PixelMaskSupport::Unsupported,
            Self::RowMajorCode { .. } | Self::PackedCoordinateList | Self::Bitmap => {
                PixelMaskSupport::Supported
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelMaskProfile {
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub maximum_entries: usize,
    pub code_bits: u32,
    pub word_count: usize,
    pub word_bits: u32,
    pub encoding: PixelMaskEncoding,
}

impl PixelMaskProfile {
    pub const fn required_word_count(
        maximum_entries: usize,
        code_bits: u32,
        word_bits: u32,
    ) -> usize {
        if code_bits == 0 || word_bits < code_bits || maximum_entries == 0 {
            return 0;
        }
        let entries_per_word = (word_bits / code_bits) as usize;
        let tail_bits = (word_bits % code_bits) as usize;
        let code_bits = code_bits as usize;
        let mut word_count = 1;
        loop {
            let capacity = entries_per_word * word_count + tail_bits * word_count / code_bits;
            if capacity >= maximum_entries {
                return word_count;
            }
            word_count += 1;
        }
    }

    pub const fn support(self) -> PixelMaskSupport {
        self.encoding.support()
    }

    pub const fn entries_per_word(self) -> usize {
        if self.code_bits == 0 || self.word_bits < self.code_bits {
            return 0;
        }
        (self.word_bits / self.code_bits) as usize
    }

    pub const fn tail_bits_per_word(self) -> u32 {
        if self.code_bits == 0 || self.word_bits < self.code_bits {
            return 0;
        }
        self.word_bits % self.code_bits
    }

    pub const fn capacity_entries(self) -> usize {
        if self.code_bits == 0 || self.word_count == 0 || self.word_bits < self.code_bits {
            return 0;
        }
        let whole_entries = self.entries_per_word() * self.word_count;
        let tail_lane_bits = self.tail_bits_per_word() as usize * self.word_count;
        whole_entries + tail_lane_bits / self.code_bits as usize
    }

    pub const fn coordinate_bits(self) -> (u32, u32) {
        (
            u32::BITS - self.sensor_width.saturating_sub(1).leading_zeros(),
            u32::BITS - self.sensor_height.saturating_sub(1).leading_zeros(),
        )
    }

    pub const fn mask_words(self) -> usize {
        self.word_count
    }

    pub fn sensor_geometry(self) -> Result<SensorGeometry, PixelMaskProfileError> {
        SensorGeometry::new_bounded(self.sensor_width, self.sensor_height, PREVIEW_SENSOR_BOUNDS)
            .map_err(|error| match error {
                SensorGeometryError::ZeroDimension { .. } => PixelMaskProfileError::ZeroGeometry,
                SensorGeometryError::EdgeExceeded { .. }
                | SensorGeometryError::PixelCountExceeded { .. }
                | SensorGeometryError::PixelCountOverflow { .. } => {
                    PixelMaskProfileError::GeometryBeyondSensorBounds {
                        width: self.sensor_width,
                        height: self.sensor_height,
                    }
                }
            })
    }

    pub fn validate(self) -> Result<(), PixelMaskProfileError> {
        if !self.support().is_supported() {
            return Err(PixelMaskProfileError::UnsupportedEncoding);
        }
        let geometry = self.sensor_geometry()?;
        if self.maximum_entries == 0 {
            return Err(PixelMaskProfileError::ZeroMaximumEntries);
        }
        if self.word_bits == 0 || self.word_bits > u64::BITS {
            return Err(PixelMaskProfileError::InvalidWordBits {
                word_bits: self.word_bits,
            });
        }
        if self.code_bits == 0 || self.code_bits > self.word_bits {
            return Err(PixelMaskProfileError::InvalidCodeBits {
                code_bits: self.code_bits,
                word_bits: self.word_bits,
            });
        }
        if self.word_count == 0 {
            return Err(PixelMaskProfileError::ZeroWordCount);
        }
        if self.capacity_entries() < self.maximum_entries {
            return Err(PixelMaskProfileError::InsufficientCapacity {
                capacity_entries: self.capacity_entries(),
                maximum_entries: self.maximum_entries,
            });
        }
        match self.encoding {
            PixelMaskEncoding::RowMajorCode { index_offset } => {
                let maximum_index = u64::from(self.sensor_height - 1)
                    .saturating_mul(u64::from(self.sensor_width))
                    .saturating_add(u64::from(self.sensor_width - 1))
                    .saturating_add(u64::from(index_offset));
                self.require_code_fits(maximum_index)?;
            }
            PixelMaskEncoding::PackedCoordinateList => {
                let (x_bits, y_bits) = self.coordinate_bits();
                if x_bits + y_bits > self.code_bits {
                    return Err(PixelMaskProfileError::CoordinateFieldsExceedCodeBits {
                        x_bits,
                        y_bits,
                        code_bits: self.code_bits,
                    });
                }
            }
            PixelMaskEncoding::Bitmap => {
                if self.code_bits != 1 {
                    return Err(PixelMaskProfileError::BitmapCodeBits {
                        code_bits: self.code_bits,
                    });
                }
                let pixels = geometry.pixel_count();
                if pixels > self.maximum_entries as u64 {
                    return Err(PixelMaskProfileError::BitmapEntriesBelowPixels {
                        maximum_entries: self.maximum_entries,
                        pixels,
                    });
                }
            }
            PixelMaskEncoding::Unsupported => {
                return Err(PixelMaskProfileError::UnsupportedEncoding);
            }
        }
        Ok(())
    }

    pub fn pixel_code(self, x: u16, y: u16) -> Option<u64> {
        if u32::from(x) >= self.sensor_width || u32::from(y) >= self.sensor_height {
            return None;
        }
        match self.encoding {
            PixelMaskEncoding::RowMajorCode { index_offset } => {
                let code = u64::from(y)
                    .saturating_mul(u64::from(self.sensor_width))
                    .saturating_add(u64::from(x))
                    .saturating_add(u64::from(index_offset));
                (self.code_bits >= u64::BITS || code < (1_u64 << self.code_bits)).then_some(code)
            }
            PixelMaskEncoding::PackedCoordinateList => {
                let (x_bits, y_bits) = self.coordinate_bits();
                if x_bits + y_bits > self.code_bits {
                    return None;
                }
                Some(u64::from(x) | (u64::from(y) << x_bits))
            }
            PixelMaskEncoding::Bitmap => Some(1),
            PixelMaskEncoding::Unsupported => None,
        }
    }

    pub fn pixel_from_code(self, code: u64) -> Option<(u16, u16)> {
        match self.encoding {
            PixelMaskEncoding::RowMajorCode { index_offset } => {
                let index = code.checked_sub(u64::from(index_offset))?;
                let pixels = u64::from(self.sensor_width) * u64::from(self.sensor_height);
                if index >= pixels {
                    return None;
                }
                Some((
                    (index % u64::from(self.sensor_width)) as u16,
                    (index / u64::from(self.sensor_width)) as u16,
                ))
            }
            PixelMaskEncoding::PackedCoordinateList => {
                let (x_bits, y_bits) = self.coordinate_bits();
                let field_bits = x_bits + y_bits;
                if field_bits > u64::BITS {
                    return None;
                }
                if field_bits < u64::BITS && code >> field_bits != 0 {
                    return None;
                }
                let x = if x_bits == 0 {
                    0
                } else {
                    (code & ((1_u64 << x_bits) - 1)) as u32
                };
                let y = (code >> x_bits) as u32;
                if x >= self.sensor_width || y >= self.sensor_height {
                    return None;
                }
                Some((x as u16, y as u16))
            }
            PixelMaskEncoding::Bitmap | PixelMaskEncoding::Unsupported => None,
        }
    }

    pub fn place_pixel(
        self,
        mask: &mut [u64],
        ordinal: usize,
        x: u16,
        y: u16,
    ) -> Result<(), PixelMaskProfileError> {
        if !self.support().is_supported() {
            return Err(PixelMaskProfileError::UnsupportedEncoding);
        }
        if mask.len() != self.word_count {
            return Err(PixelMaskProfileError::MaskWordCount {
                expected: self.word_count,
                actual: mask.len(),
            });
        }
        if u32::from(x) >= self.sensor_width || u32::from(y) >= self.sensor_height {
            return Err(PixelMaskProfileError::PixelOutOfBounds {
                x,
                y,
                width: self.sensor_width,
                height: self.sensor_height,
            });
        }
        let slot = match self.encoding {
            PixelMaskEncoding::Bitmap => {
                usize::from(y) * self.sensor_width as usize + usize::from(x)
            }
            PixelMaskEncoding::RowMajorCode { .. } | PixelMaskEncoding::PackedCoordinateList => {
                ordinal
            }
            PixelMaskEncoding::Unsupported => {
                return Err(PixelMaskProfileError::UnsupportedEncoding);
            }
        };
        let code = match self.encoding {
            PixelMaskEncoding::Bitmap => 1,
            PixelMaskEncoding::RowMajorCode { .. } | PixelMaskEncoding::PackedCoordinateList => {
                self.pixel_code(x, y)
                    .ok_or(PixelMaskProfileError::CodeExceedsWidth {
                        code: u64::from(y) * u64::from(self.sensor_width) + u64::from(x),
                        code_bits: self.code_bits,
                    })?
            }
            PixelMaskEncoding::Unsupported => {
                return Err(PixelMaskProfileError::UnsupportedEncoding);
            }
        };
        if slot >= self.maximum_entries {
            return Err(PixelMaskProfileError::EntryBeyondMask {
                slot,
                maximum_entries: self.maximum_entries,
            });
        }
        self.write_code(mask, slot, code)
    }

    pub fn read_entry(self, mask: &[u64], slot: usize) -> Option<u64> {
        if mask.len() != self.word_count || slot >= self.maximum_entries {
            return None;
        }
        let entries_per_word = self.entries_per_word();
        if entries_per_word == 0 {
            return None;
        }
        let whole_entries = entries_per_word * self.word_count;
        if slot < whole_entries {
            let word = slot / entries_per_word;
            let shift = (slot % entries_per_word) as u32 * self.code_bits;
            let word_value = *mask.get(word)?;
            let code = (word_value >> shift) & code_mask(self.code_bits);
            return Some(code);
        }
        let spare_bits = self.tail_bits_per_word() as usize;
        if spare_bits == 0 {
            return None;
        }
        let base_shift = entries_per_word as u32 * self.code_bits;
        let tail = slot - whole_entries;
        let mut code = 0_u64;
        for bit in 0..self.code_bits {
            let lane_bit = tail * self.code_bits as usize + bit as usize;
            let word = lane_bit / spare_bits;
            if word >= self.word_count {
                return None;
            }
            let shift = base_shift + (lane_bit % spare_bits) as u32;
            let word_value = *mask.get(word)?;
            code |= ((word_value >> shift) & 1) << bit;
        }
        Some(code)
    }

    fn require_code_fits(self, code: u64) -> Result<(), PixelMaskProfileError> {
        if self.code_bits < u64::BITS && code >= (1_u64 << self.code_bits) {
            return Err(PixelMaskProfileError::CodeExceedsWidth {
                code,
                code_bits: self.code_bits,
            });
        }
        Ok(())
    }

    fn write_code(
        self,
        mask: &mut [u64],
        slot: usize,
        code: u64,
    ) -> Result<(), PixelMaskProfileError> {
        self.require_code_fits(code)?;
        let entries_per_word = self.entries_per_word();
        if entries_per_word == 0 {
            return Err(PixelMaskProfileError::InvalidCodeBits {
                code_bits: self.code_bits,
                word_bits: self.word_bits,
            });
        }
        let whole_entries = entries_per_word * self.word_count;
        if slot < whole_entries {
            let word = slot / entries_per_word;
            let shift = (slot % entries_per_word) as u32 * self.code_bits;
            match mask.get_mut(word) {
                Some(word_value) => *word_value |= code << shift,
                None => {
                    return Err(PixelMaskProfileError::MaskWordCount {
                        expected: self.word_count,
                        actual: mask.len(),
                    });
                }
            }
            return Ok(());
        }
        let spare_bits = self.tail_bits_per_word() as usize;
        if spare_bits == 0 {
            return Err(PixelMaskProfileError::InsufficientCapacity {
                capacity_entries: self.capacity_entries(),
                maximum_entries: self.maximum_entries,
            });
        }
        let base_shift = entries_per_word as u32 * self.code_bits;
        let tail = slot - whole_entries;
        for bit in 0..self.code_bits {
            let lane_bit = tail * self.code_bits as usize + bit as usize;
            let word = lane_bit / spare_bits;
            if word >= self.word_count {
                return Err(PixelMaskProfileError::InsufficientCapacity {
                    capacity_entries: self.capacity_entries(),
                    maximum_entries: self.maximum_entries,
                });
            }
            let shift = base_shift + (lane_bit % spare_bits) as u32;
            match mask.get_mut(word) {
                Some(word_value) => *word_value |= ((code >> bit) & 1) << shift,
                None => {
                    return Err(PixelMaskProfileError::MaskWordCount {
                        expected: self.word_count,
                        actual: mask.len(),
                    });
                }
            }
        }
        Ok(())
    }
}

fn code_mask(code_bits: u32) -> u64 {
    if code_bits >= u64::BITS {
        u64::MAX
    } else {
        (1_u64 << code_bits) - 1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotPixelDetectionProfile {
    pub median_multiplier: u32,
    pub minimum_events: u64,
    pub candidate_limit: usize,
    pub baseline_window: Duration,
}

impl HotPixelDetectionProfile {
    pub fn validate(self) -> Result<(), HotPixelDetectionProfileError> {
        if self.median_multiplier == 0 {
            return Err(HotPixelDetectionProfileError::MedianMultiplier);
        }
        if self.minimum_events == 0 {
            return Err(HotPixelDetectionProfileError::MinimumEvents);
        }
        if self.candidate_limit == 0 {
            return Err(HotPixelDetectionProfileError::CandidateLimit);
        }
        if self.baseline_window.is_zero() {
            return Err(HotPixelDetectionProfileError::BaselineWindow);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotPixelProfile {
    pub mask: PixelMaskProfile,
    pub detection: HotPixelDetectionProfile,
}

impl HotPixelProfile {
    pub fn validate(self) -> Result<(), HotPixelProfileError> {
        self.mask.validate().map_err(HotPixelProfileError::Mask)?;
        self.detection
            .validate()
            .map_err(HotPixelProfileError::Detection)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelProfileError {
    Mask(PixelMaskProfileError),
    Detection(HotPixelDetectionProfileError),
}

impl Display for HotPixelProfileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mask(error) => write!(formatter, "{error}"),
            Self::Detection(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for HotPixelProfileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Mask(error) => Some(error),
            Self::Detection(error) => Some(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelMaskProfileError {
    UnsupportedEncoding,
    ZeroGeometry,
    GeometryBeyondSensorBounds {
        width: u32,
        height: u32,
    },
    ZeroMaximumEntries,
    InvalidWordBits {
        word_bits: u32,
    },
    InvalidCodeBits {
        code_bits: u32,
        word_bits: u32,
    },
    ZeroWordCount,
    InsufficientCapacity {
        capacity_entries: usize,
        maximum_entries: usize,
    },
    CodeExceedsWidth {
        code: u64,
        code_bits: u32,
    },
    CoordinateFieldsExceedCodeBits {
        x_bits: u32,
        y_bits: u32,
        code_bits: u32,
    },
    BitmapCodeBits {
        code_bits: u32,
    },
    BitmapEntriesBelowPixels {
        maximum_entries: usize,
        pixels: u64,
    },
    MaskWordCount {
        expected: usize,
        actual: usize,
    },
    EntryBeyondMask {
        slot: usize,
        maximum_entries: usize,
    },
    PixelOutOfBounds {
        x: u16,
        y: u16,
        width: u32,
        height: u32,
    },
}

impl Display for PixelMaskProfileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedEncoding => {
                write!(formatter, "pixel masks are unsupported for this device")
            }
            Self::ZeroGeometry => {
                write!(
                    formatter,
                    "pixel-mask geometry requires nonzero width and height"
                )
            }
            Self::GeometryBeyondSensorBounds { width, height } => write!(
                formatter,
                "pixel-mask geometry {width}x{height} is outside the supported sensor bounds"
            ),
            Self::ZeroMaximumEntries => {
                write!(formatter, "pixel-mask profile requires at least one entry")
            }
            Self::InvalidWordBits { word_bits } => write!(
                formatter,
                "pixel-mask word width {word_bits} is outside 1..=64 bits"
            ),
            Self::InvalidCodeBits {
                code_bits,
                word_bits,
            } => write!(
                formatter,
                "pixel-mask code width {code_bits} is outside 1..={word_bits} bits"
            ),
            Self::ZeroWordCount => {
                write!(formatter, "pixel-mask profile requires at least one word")
            }
            Self::InsufficientCapacity {
                capacity_entries,
                maximum_entries,
            } => write!(
                formatter,
                "pixel-mask capacity {capacity_entries} cannot hold {maximum_entries} entries"
            ),
            Self::CodeExceedsWidth { code, code_bits } => {
                write!(
                    formatter,
                    "pixel-mask code {code} does not fit {code_bits} bits"
                )
            }
            Self::CoordinateFieldsExceedCodeBits {
                x_bits,
                y_bits,
                code_bits,
            } => write!(
                formatter,
                "pixel-mask coordinate fields require {x_bits}+{y_bits} bits, above {code_bits} code bits"
            ),
            Self::BitmapCodeBits { code_bits } => write!(
                formatter,
                "bitmap pixel masks require one-bit codes, found {code_bits}"
            ),
            Self::BitmapEntriesBelowPixels {
                maximum_entries,
                pixels,
            } => write!(
                formatter,
                "bitmap pixel masks require {pixels} entries, found {maximum_entries}"
            ),
            Self::MaskWordCount { expected, actual } => {
                write!(
                    formatter,
                    "pixel mask has {actual} words, expected {expected}"
                )
            }
            Self::EntryBeyondMask {
                slot,
                maximum_entries,
            } => write!(
                formatter,
                "pixel-mask slot {slot} is above {maximum_entries} entries"
            ),
            Self::PixelOutOfBounds {
                x,
                y,
                width,
                height,
            } => write!(
                formatter,
                "pixel ({x},{y}) is outside {width}x{height} geometry"
            ),
        }
    }
}

impl Error for PixelMaskProfileError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelDetectionProfileError {
    MedianMultiplier,
    MinimumEvents,
    CandidateLimit,
    BaselineWindow,
}

impl Display for HotPixelDetectionProfileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MedianMultiplier => write!(
                formatter,
                "hot-pixel detection median multiplier must be at least one"
            ),
            Self::MinimumEvents => write!(
                formatter,
                "hot-pixel detection minimum events must be at least one"
            ),
            Self::CandidateLimit => write!(
                formatter,
                "hot-pixel detection candidate limit must be at least one"
            ),
            Self::BaselineWindow => {
                write!(
                    formatter,
                    "hot-pixel detection baseline window must be nonzero"
                )
            }
        }
    }
}

impl Error for HotPixelDetectionProfileError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evk4_pixel_mask_word_count_is_derived_from_profile_capacity() {
        assert_eq!(PixelMaskProfile::required_word_count(64, 21, 64), 21);
        assert_eq!(PixelMaskProfile::required_word_count(64, 32, 64), 32);
        assert_eq!(
            EVK4_PIXEL_MASK_PROFILE.word_count,
            PixelMaskProfile::required_word_count(
                EVK4_PIXEL_MASK_PROFILE.maximum_entries,
                EVK4_PIXEL_MASK_PROFILE.code_bits,
                EVK4_PIXEL_MASK_PROFILE.word_bits,
            )
        );
        assert_eq!(EVK4_PIXEL_MASK_WORDS, 21);
        assert_eq!(
            EVK4_PIXEL_MASK_PROFILE.capacity_entries(),
            EVK4_PIXEL_MASK_PROFILE.maximum_entries
        );
    }
}
