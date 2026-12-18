use std::{
    error::Error,
    fmt::{Display, Formatter},
};

pub const EVK4_SENSOR_WIDTH_PX: u32 = 1280;
pub const EVK4_SENSOR_HEIGHT_PX: u32 = 720;
pub const MAX_NATIVE_PREVIEW_EDGE: u32 = 1280;
pub const MAX_SENSOR_EDGE_PX: u32 = 65_536;
pub const MAX_SENSOR_PIXELS: u64 = 64_000_000;
pub const MAX_UINT16_SENSOR_EDGE_PX: u32 = u16::MAX as u32;
pub const RAW_EVT3_MAX_SENSOR_EDGE_PX: u32 = 65_535;
pub const RAW_EVT3_MAX_SENSOR_PIXELS: u64 = 16_777_216;
pub const RERUN_PROJECTION_MAX_PIXELS: u64 = 2_073_600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorGeometryBounds {
    max_edge_px: u32,
    max_pixels: u64,
}

impl SensorGeometryBounds {
    pub const fn new(max_edge_px: u32, max_pixels: u64) -> Self {
        Self {
            max_edge_px,
            max_pixels,
        }
    }

    pub const fn max_edge_px(self) -> u32 {
        self.max_edge_px
    }

    pub const fn max_pixels(self) -> u64 {
        self.max_pixels
    }
}

pub const PREVIEW_SENSOR_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(MAX_NATIVE_PREVIEW_EDGE, 1_638_400);
pub const NATIVE_SENSOR_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(MAX_SENSOR_EDGE_PX, MAX_SENSOR_PIXELS);
pub const UINT16_SENSOR_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(MAX_UINT16_SENSOR_EDGE_PX, 4_294_836_225);
pub const RAW_EVT3_SENSOR_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(RAW_EVT3_MAX_SENSOR_EDGE_PX, RAW_EVT3_MAX_SENSOR_PIXELS);
pub const RERUN_PROJECTION_SENSOR_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(MAX_SENSOR_EDGE_PX, RERUN_PROJECTION_MAX_PIXELS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryAxis {
    Width,
    Height,
}

impl Display for GeometryAxis {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Width => "width",
            Self::Height => "height",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorGeometryError {
    ZeroDimension {
        width: u32,
        height: u32,
    },
    EdgeExceeded {
        width: u32,
        height: u32,
        max_edge_px: u32,
    },
    PixelCountExceeded {
        width: u32,
        height: u32,
        pixels: u64,
        max_pixels: u64,
    },
    PixelCountOverflow {
        width: u32,
        height: u32,
    },
}

impl Display for SensorGeometryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroDimension { width, height } => write!(
                formatter,
                "sensor geometry requires nonzero dimensions, received {width}x{height}"
            ),
            Self::EdgeExceeded {
                width,
                height,
                max_edge_px,
            } => write!(
                formatter,
                "sensor geometry {width}x{height} exceeds the {max_edge_px}-pixel edge bound"
            ),
            Self::PixelCountExceeded {
                width,
                height,
                pixels,
                max_pixels,
            } => write!(
                formatter,
                "sensor geometry {width}x{height} has {pixels} pixels, above the {max_pixels}-pixel bound"
            ),
            Self::PixelCountOverflow { width, height } => write!(
                formatter,
                "sensor geometry {width}x{height} pixel count exceeds addressable memory"
            ),
        }
    }
}

impl Error for SensorGeometryError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SensorGeometry {
    width: u32,
    height: u32,
    pixels: u64,
}

impl SensorGeometry {
    pub fn new(width: u32, height: u32) -> Result<Self, SensorGeometryError> {
        Self::new_bounded(width, height, NATIVE_SENSOR_BOUNDS)
    }

    pub fn new_bounded(
        width: u32,
        height: u32,
        bounds: SensorGeometryBounds,
    ) -> Result<Self, SensorGeometryError> {
        if width == 0 || height == 0 {
            return Err(SensorGeometryError::ZeroDimension { width, height });
        }
        if width > bounds.max_edge_px || height > bounds.max_edge_px {
            return Err(SensorGeometryError::EdgeExceeded {
                width,
                height,
                max_edge_px: bounds.max_edge_px,
            });
        }
        let pixels = u64::from(width) * u64::from(height);
        if pixels > bounds.max_pixels {
            return Err(SensorGeometryError::PixelCountExceeded {
                width,
                height,
                pixels,
                max_pixels: bounds.max_pixels,
            });
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    const fn from_validated(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: width as u64 * height as u64,
        }
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }

    pub const fn pixel_count(self) -> u64 {
        self.pixels
    }

    pub fn pixel_count_usize(self) -> Result<usize, SensorGeometryError> {
        let Ok(pixels) = usize::try_from(self.pixels) else {
            return Err(SensorGeometryError::PixelCountOverflow {
                width: self.width,
                height: self.height,
            });
        };
        Ok(pixels)
    }

    pub fn pixel_bytes(self, bytes_per_pixel: usize) -> Result<usize, SensorGeometryError> {
        self.pixel_count_usize()?
            .checked_mul(bytes_per_pixel)
            .ok_or(SensorGeometryError::PixelCountOverflow {
                width: self.width,
                height: self.height,
            })
    }

    pub const fn contains(self, x: u16, y: u16) -> bool {
        (x as u32) < self.width && (y as u32) < self.height
    }

    pub const fn contains_coordinate(self, x: u32, y: u32) -> bool {
        x < self.width && y < self.height
    }

    pub const fn fits_within(self, outer: Self) -> bool {
        self.width <= outer.width && self.height <= outer.height
    }

    pub const fn x_mask_profile(self) -> SensorMaskProfile {
        SensorMaskProfile::from_bit_count(self.width)
    }

    pub const fn y_mask_profile(self) -> SensorMaskProfile {
        SensorMaskProfile::from_bit_count(self.height)
    }
}

pub const EVK4_SENSOR_GEOMETRY: SensorGeometry =
    SensorGeometry::from_validated(EVK4_SENSOR_WIDTH_PX, EVK4_SENSOR_HEIGHT_PX);
pub const EVK4_X_MASK_PROFILE: SensorMaskProfile = EVK4_SENSOR_GEOMETRY.x_mask_profile();
pub const EVK4_Y_MASK_PROFILE: SensorMaskProfile = EVK4_SENSOR_GEOMETRY.y_mask_profile();
pub const EVK4_X_MASK_WORDS: usize = EVK4_X_MASK_PROFILE.word_count();
pub const EVK4_Y_MASK_WORDS: usize = EVK4_Y_MASK_PROFILE.word_count();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorMaskError {
    WordCount { expected: usize, actual: usize },
    TrailingBitsOccupied { last_word: u64, allowed_mask: u64 },
}

impl Display for SensorMaskError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WordCount { expected, actual } => {
                write!(formatter, "mask has {actual} words, expected {expected}")
            }
            Self::TrailingBitsOccupied {
                last_word,
                allowed_mask,
            } => write!(
                formatter,
                "mask last word {last_word:#x} sets bits outside {allowed_mask:#x}"
            ),
        }
    }
}

impl Error for SensorMaskError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorMaskProfile {
    bit_count: u32,
    word_count: usize,
    trailing_bits: u32,
}

impl SensorMaskProfile {
    pub const fn from_bit_count(bit_count: u32) -> Self {
        let word_count = (bit_count as usize).div_ceil(u64::BITS as usize);
        let trailing_bits = bit_count % u64::BITS;
        Self {
            bit_count,
            word_count,
            trailing_bits,
        }
    }

    pub const fn bit_count(self) -> u32 {
        self.bit_count
    }

    pub const fn word_count(self) -> usize {
        self.word_count
    }

    pub const fn trailing_bits(self) -> u32 {
        self.trailing_bits
    }

    pub const fn last_word_valid_bits(self) -> u32 {
        if self.trailing_bits == 0 && self.word_count != 0 {
            u64::BITS
        } else {
            self.trailing_bits
        }
    }

    pub const fn last_word_mask(self) -> u64 {
        let valid = self.last_word_valid_bits();
        if valid >= u64::BITS {
            u64::MAX
        } else if valid == 0 {
            0
        } else {
            (1_u64 << valid) - 1
        }
    }

    pub fn validate_words(self, words: &[u64]) -> Result<(), SensorMaskError> {
        if words.len() != self.word_count {
            return Err(SensorMaskError::WordCount {
                expected: self.word_count,
                actual: words.len(),
            });
        }
        let Some(last_word) = words.last().copied() else {
            return Ok(());
        };
        let allowed_mask = self.last_word_mask();
        if last_word & !allowed_mask != 0 {
            return Err(SensorMaskError::TrailingBitsOccupied {
                last_word,
                allowed_mask,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewEdgeError {
    Zero,
    ExceedsMaximum { value: u32, max_edge_px: u32 },
}

impl Display for PreviewEdgeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Zero => formatter.write_str("preview edge must be positive"),
            Self::ExceedsMaximum { value, max_edge_px } => write!(
                formatter,
                "preview edge {value} exceeds the {max_edge_px}-pixel maximum"
            ),
        }
    }
}

impl Error for PreviewEdgeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PreviewEdge(u32);

impl PreviewEdge {
    pub const MAX: u32 = MAX_NATIVE_PREVIEW_EDGE;

    pub fn new(value: u32) -> Result<Self, PreviewEdgeError> {
        if value == 0 {
            return Err(PreviewEdgeError::Zero);
        }
        if value > Self::MAX {
            return Err(PreviewEdgeError::ExceedsMaximum {
                value,
                max_edge_px: Self::MAX,
            });
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for PreviewEdge {
    type Error = PreviewEdgeError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PreviewEdge> for u32 {
    fn from(value: PreviewEdge) -> Self {
        value.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameGeometryError {
    Sensor(SensorGeometryError),
    FrameEdge {
        axis: GeometryAxis,
        error: PreviewEdgeError,
    },
    FrameExceedsSensor {
        frame_width: u32,
        frame_height: u32,
        sensor_width: u32,
        sensor_height: u32,
    },
    PixelLengthMismatch {
        expected: usize,
        actual: usize,
    },
    PixelCountOverflow {
        width: u32,
        height: u32,
    },
}

impl Display for FrameGeometryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sensor(error) => write!(formatter, "sensor geometry is invalid: {error}"),
            Self::FrameEdge { axis, error } => {
                write!(formatter, "frame {axis} is invalid: {error}")
            }
            Self::FrameExceedsSensor {
                frame_width,
                frame_height,
                sensor_width,
                sensor_height,
            } => write!(
                formatter,
                "frame {frame_width}x{frame_height} exceeds sensor geometry {sensor_width}x{sensor_height}"
            ),
            Self::PixelLengthMismatch { expected, actual } => write!(
                formatter,
                "frame pixel length {actual} does not match the expected {expected} pixels"
            ),
            Self::PixelCountOverflow { width, height } => write!(
                formatter,
                "frame geometry {width}x{height} pixel count exceeds addressable memory"
            ),
        }
    }
}

impl Error for FrameGeometryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sensor(error) => Some(error),
            Self::FrameEdge { error, .. } => Some(error),
            Self::FrameExceedsSensor { .. }
            | Self::PixelLengthMismatch { .. }
            | Self::PixelCountOverflow { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameGeometry {
    sensor: SensorGeometry,
    width: PreviewEdge,
    height: PreviewEdge,
    pixels: usize,
}

impl FrameGeometry {
    pub fn new(
        width: u32,
        height: u32,
        sensor_width: u32,
        sensor_height: u32,
    ) -> Result<Self, FrameGeometryError> {
        let sensor =
            SensorGeometry::new(sensor_width, sensor_height).map_err(FrameGeometryError::Sensor)?;
        Self::from_sensor(sensor, width, height)
    }

    pub fn from_sensor(
        sensor: SensorGeometry,
        width: u32,
        height: u32,
    ) -> Result<Self, FrameGeometryError> {
        let width_edge =
            PreviewEdge::new(width).map_err(|error| FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error,
            })?;
        let height_edge =
            PreviewEdge::new(height).map_err(|error| FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Height,
                error,
            })?;
        if width > sensor.width() || height > sensor.height() {
            return Err(FrameGeometryError::FrameExceedsSensor {
                frame_width: width,
                frame_height: height,
                sensor_width: sensor.width(),
                sensor_height: sensor.height(),
            });
        }
        let Ok(pixels) = usize::try_from(u64::from(width) * u64::from(height)) else {
            return Err(FrameGeometryError::PixelCountOverflow { width, height });
        };
        Ok(Self {
            sensor,
            width: width_edge,
            height: height_edge,
            pixels,
        })
    }

    pub const fn sensor(self) -> SensorGeometry {
        self.sensor
    }

    pub const fn width(self) -> u32 {
        self.width.get()
    }

    pub const fn height(self) -> u32 {
        self.height.get()
    }

    pub const fn pixel_count(self) -> usize {
        self.pixels
    }

    pub fn validate_pixels(self, pixels_len: usize) -> Result<(), FrameGeometryError> {
        if pixels_len != self.pixels {
            return Err(FrameGeometryError::PixelLengthMismatch {
                expected: self.pixels,
                actual: pixels_len,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn evk4_linear_masks_derive_word_counts_and_trailing_bit_limits(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(EVK4_X_MASK_PROFILE.bit_count(), 1280);
        assert_eq!(EVK4_X_MASK_PROFILE.word_count(), 20);
        assert_eq!(EVK4_X_MASK_PROFILE.trailing_bits(), 0);
        assert_eq!(EVK4_X_MASK_PROFILE.last_word_valid_bits(), 64);
        assert_eq!(EVK4_Y_MASK_PROFILE.bit_count(), 720);
        assert_eq!(EVK4_Y_MASK_PROFILE.word_count(), 12);
        assert_eq!(EVK4_Y_MASK_PROFILE.trailing_bits(), 16);
        assert_eq!(EVK4_Y_MASK_PROFILE.last_word_valid_bits(), 16);
        assert_eq!(EVK4_Y_MASK_PROFILE.last_word_mask(), 0xFFFF);
        let mut x_words = [0_u64; EVK4_X_MASK_WORDS];
        {
            let last_x = x_words
                .last_mut()
                .ok_or_else(|| test_error("x mask missing last word"))?;
            *last_x = u64::MAX;
        }
        assert_eq!(EVK4_X_MASK_PROFILE.validate_words(&x_words), Ok(()));
        let mut y_words = [0_u64; EVK4_Y_MASK_WORDS];
        {
            let short_y_words = y_words
                .get(..EVK4_Y_MASK_WORDS.saturating_sub(1))
                .ok_or_else(|| test_error("y mask missing prefix"))?;
            assert_eq!(
                EVK4_Y_MASK_PROFILE.validate_words(short_y_words),
                Err(SensorMaskError::WordCount {
                    expected: 12,
                    actual: 11,
                })
            );
        }
        {
            let last_y = y_words
                .last_mut()
                .ok_or_else(|| test_error("y mask missing last word"))?;
            *last_y = 0xFFFF;
        }
        assert_eq!(EVK4_Y_MASK_PROFILE.validate_words(&y_words), Ok(()));
        {
            let last_y = y_words
                .last_mut()
                .ok_or_else(|| test_error("y mask missing last word"))?;
            *last_y = 1 << 16;
        }
        assert_eq!(
            EVK4_Y_MASK_PROFILE.validate_words(&y_words),
            Err(SensorMaskError::TrailingBitsOccupied {
                last_word: 1 << 16,
                allowed_mask: 0xFFFF,
            })
        );
        Ok(())
    }

    #[test]
    fn sensor_geometry_accepts_evk4_and_reports_structured_policy_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            EVK4_SENSOR_GEOMETRY,
            SensorGeometry::new(EVK4_SENSOR_WIDTH_PX, EVK4_SENSOR_HEIGHT_PX)?
        );
        assert_eq!(
            (EVK4_SENSOR_GEOMETRY.width(), EVK4_SENSOR_GEOMETRY.height()),
            (1280, 720)
        );
        assert_eq!(EVK4_SENSOR_GEOMETRY.pixel_count(), 921_600);
        assert_eq!(
            SensorGeometry::new(0, 720),
            Err(SensorGeometryError::ZeroDimension {
                width: 0,
                height: 720
            })
        );
        assert_eq!(
            SensorGeometry::new(65537, 1),
            Err(SensorGeometryError::EdgeExceeded {
                width: 65537,
                height: 1,
                max_edge_px: MAX_SENSOR_EDGE_PX
            })
        );
        assert_eq!(
            SensorGeometry::new(65536, 977),
            Err(SensorGeometryError::PixelCountExceeded {
                width: 65536,
                height: 977,
                pixels: 64_028_672,
                max_pixels: MAX_SENSOR_PIXELS
            })
        );
        let maximum = SensorGeometry::new(8000, 8000)?;
        assert_eq!(maximum.pixel_count(), MAX_SENSOR_PIXELS);
        assert_eq!(maximum.pixel_count_usize()?, 64_000_000);
        assert_eq!(
            SensorGeometry::new(8001, 8000),
            Err(SensorGeometryError::PixelCountExceeded {
                width: 8001,
                height: 8000,
                pixels: 64_008_000,
                max_pixels: MAX_SENSOR_PIXELS
            })
        );
        assert_eq!(SensorGeometry::new(65536, 1)?.width(), 65_536);
        Ok(())
    }

    #[test]
    fn geometry_policies_keep_preview_uint16_raw_evt3_and_rerun_bounds_distinct(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let preview = SensorGeometry::new_bounded(1280, 720, PREVIEW_SENSOR_BOUNDS)?;
        assert_eq!(preview.pixel_count(), 921_600);
        assert_eq!(
            SensorGeometry::new_bounded(1281, 1, PREVIEW_SENSOR_BOUNDS),
            Err(SensorGeometryError::EdgeExceeded {
                width: 1281,
                height: 1,
                max_edge_px: MAX_NATIVE_PREVIEW_EDGE
            })
        );
        assert_eq!(
            SensorGeometry::new_bounded(0, 1, PREVIEW_SENSOR_BOUNDS),
            Err(SensorGeometryError::ZeroDimension {
                width: 0,
                height: 1
            })
        );
        let uint16 = SensorGeometry::new_bounded(65_535, 65_535, UINT16_SENSOR_BOUNDS)?;
        assert_eq!(uint16.pixel_count(), 4_294_836_225);
        assert_eq!(
            SensorGeometry::new_bounded(65_536, 1, UINT16_SENSOR_BOUNDS),
            Err(SensorGeometryError::EdgeExceeded {
                width: 65_536,
                height: 1,
                max_edge_px: MAX_UINT16_SENSOR_EDGE_PX
            })
        );
        let raw = SensorGeometry::new_bounded(65_535, 256, RAW_EVT3_SENSOR_BOUNDS)?;
        assert_eq!(raw.pixel_count(), 16_776_960);
        assert_eq!(
            SensorGeometry::new_bounded(65_535, 257, RAW_EVT3_SENSOR_BOUNDS),
            Err(SensorGeometryError::PixelCountExceeded {
                width: 65_535,
                height: 257,
                pixels: 16_842_495,
                max_pixels: RAW_EVT3_MAX_SENSOR_PIXELS
            })
        );
        assert_eq!(
            SensorGeometry::new_bounded(65_536, 1, RAW_EVT3_SENSOR_BOUNDS),
            Err(SensorGeometryError::EdgeExceeded {
                width: 65_536,
                height: 1,
                max_edge_px: RAW_EVT3_MAX_SENSOR_EDGE_PX
            })
        );
        assert!(SensorGeometry::new_bounded(1024, 1024, RAW_EVT3_SENSOR_BOUNDS).is_ok());
        let rerun = SensorGeometry::new_bounded(1920, 1080, RERUN_PROJECTION_SENSOR_BOUNDS)?;
        assert_eq!(rerun.pixel_count(), RERUN_PROJECTION_MAX_PIXELS);
        assert_eq!(
            SensorGeometry::new_bounded(1920, 1081, RERUN_PROJECTION_SENSOR_BOUNDS),
            Err(SensorGeometryError::PixelCountExceeded {
                width: 1920,
                height: 1081,
                pixels: 2_075_520,
                max_pixels: RERUN_PROJECTION_MAX_PIXELS
            })
        );
        assert_eq!(
            SensorGeometry::new_bounded(65_537, 1, RERUN_PROJECTION_SENSOR_BOUNDS),
            Err(SensorGeometryError::EdgeExceeded {
                width: 65_537,
                height: 1,
                max_edge_px: MAX_SENSOR_EDGE_PX
            })
        );
        Ok(())
    }

    #[test]
    fn sensor_geometry_detects_byte_count_overflow_without_wrapping(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let huge = SensorGeometry::new_bounded(
            u32::MAX,
            u32::MAX,
            SensorGeometryBounds::new(u32::MAX, u64::MAX),
        )?;
        assert_eq!(
            huge.pixel_count(),
            u64::from(u32::MAX) * u64::from(u32::MAX)
        );
        assert_eq!(
            huge.pixel_bytes(4),
            Err(SensorGeometryError::PixelCountOverflow {
                width: u32::MAX,
                height: u32::MAX
            })
        );
        Ok(())
    }

    #[test]
    fn preview_edge_rejects_zero_and_values_above_the_wire_limit(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(PreviewEdge::new(0), Err(PreviewEdgeError::Zero));
        assert_eq!(
            PreviewEdge::new(1281),
            Err(PreviewEdgeError::ExceedsMaximum {
                value: 1281,
                max_edge_px: MAX_NATIVE_PREVIEW_EDGE
            })
        );
        assert_eq!(PreviewEdge::new(1)?.get(), 1);
        assert_eq!(PreviewEdge::new(1280)?.get(), 1280);
        assert_eq!(PreviewEdge::try_from(2)?.get(), 2);
        assert_eq!(u32::from(PreviewEdge::new(3)?), 3);
        Ok(())
    }

    #[test]
    fn frame_geometry_reports_zero_bounds_mismatch_and_maximum_dimensions(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let maximum = FrameGeometry::new(1280, 1280, 1280, 1280)?;
        assert_eq!(maximum.width(), 1280);
        assert_eq!(maximum.height(), 1280);
        assert_eq!(maximum.sensor(), SensorGeometry::new(1280, 1280)?);
        assert_eq!(maximum.pixel_count(), 1_638_400);
        assert_eq!(maximum.validate_pixels(1_638_400), Ok(()));
        assert_eq!(
            maximum.validate_pixels(1_638_399),
            Err(FrameGeometryError::PixelLengthMismatch {
                expected: 1_638_400,
                actual: 1_638_399
            })
        );
        assert_eq!(
            FrameGeometry::new(0, 1, 1280, 720),
            Err(FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::Zero
            })
        );
        assert_eq!(
            FrameGeometry::new(1, 0, 1280, 720),
            Err(FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Height,
                error: PreviewEdgeError::Zero
            })
        );
        assert_eq!(
            FrameGeometry::new(1281, 1, 1280, 720),
            Err(FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::ExceedsMaximum {
                    value: 1281,
                    max_edge_px: MAX_NATIVE_PREVIEW_EDGE
                }
            })
        );
        assert_eq!(
            FrameGeometry::new(1, 1, 0, 720),
            Err(FrameGeometryError::Sensor(
                SensorGeometryError::ZeroDimension {
                    width: 0,
                    height: 720
                }
            ))
        );
        assert_eq!(
            FrameGeometry::new(1, 1, 65537, 1),
            Err(FrameGeometryError::Sensor(
                SensorGeometryError::EdgeExceeded {
                    width: 65537,
                    height: 1,
                    max_edge_px: MAX_SENSOR_EDGE_PX
                }
            ))
        );
        assert_eq!(
            FrameGeometry::new(2, 2, 1, 4),
            Err(FrameGeometryError::FrameExceedsSensor {
                frame_width: 2,
                frame_height: 2,
                sensor_width: 1,
                sensor_height: 4
            })
        );
        assert_eq!(
            FrameGeometry::new(u32::MAX, u32::MAX, u32::MAX, u32::MAX),
            Err(FrameGeometryError::Sensor(
                SensorGeometryError::EdgeExceeded {
                    width: u32::MAX,
                    height: u32::MAX,
                    max_edge_px: MAX_SENSOR_EDGE_PX
                }
            ))
        );
        assert_eq!(
            FrameGeometry::new(u32::MAX, u32::MAX, 1_280, 720),
            Err(FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::ExceedsMaximum {
                    value: u32::MAX,
                    max_edge_px: MAX_NATIVE_PREVIEW_EDGE
                }
            })
        );
        Ok(())
    }
}
