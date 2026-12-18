use std::fmt::{Display, Formatter};
use std::sync::Arc;

use native_stream_types::{
    FrameGeometry, FrameGeometryError, PREVIEW_SENSOR_BOUNDS, SensorGeometry,
};

pub use native_preview::MAX_PREVIEW_MEMORY_BYTES;

pub const PREVIEW_RGBA_BYTES_PER_PIXEL: usize = 4;
pub const PREVIEW_BACKGROUND_RGBA: [u8; 4] = [0, 0, 0, 255];
pub const PREVIEW_POSITIVE_RGBA: [u8; 4] = [255, 205, 0, 255];
pub const PREVIEW_NEGATIVE_RGBA: [u8; 4] = [0, 184, 255, 255];
pub const PREVIEW_PALETTE: [[u8; 4]; 3] = [
    PREVIEW_BACKGROUND_RGBA,
    PREVIEW_POSITIVE_RGBA,
    PREVIEW_NEGATIVE_RGBA,
];
pub const PREVIEW_DEFAULT_ASPECT_RATIO: f32 = 16.0 / 9.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewFrameError {
    Geometry(FrameGeometryError),
    MemoryBoundExceeded {
        required_bytes: usize,
        limit_bytes: usize,
    },
}

impl Display for PreviewFrameError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Geometry(error) => {
                write!(formatter, "preview frame geometry is invalid: {error}")
            }
            Self::MemoryBoundExceeded {
                required_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "preview frame payload requires {required_bytes} bytes, exceeding the {limit_bytes}-byte preview bound"
            ),
        }
    }
}

impl std::error::Error for PreviewFrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Geometry(error) => Some(error),
            Self::MemoryBoundExceeded { .. } => None,
        }
    }
}

impl From<FrameGeometryError> for PreviewFrameError {
    fn from(error: FrameGeometryError) -> Self {
        Self::Geometry(error)
    }
}

pub const fn preview_palette_rgba(pixel: u8) -> [u8; 4] {
    match pixel {
        1 => PREVIEW_POSITIVE_RGBA,
        2 => PREVIEW_NEGATIVE_RGBA,
        _ => PREVIEW_BACKGROUND_RGBA,
    }
}

pub fn validate_preview_memory_bytes(pixel_count: usize) -> Result<(), PreviewFrameError> {
    let Some(required_bytes) = pixel_count.checked_mul(PREVIEW_RGBA_BYTES_PER_PIXEL) else {
        return Err(PreviewFrameError::MemoryBoundExceeded {
            required_bytes: usize::MAX,
            limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        });
    };
    if required_bytes > MAX_PREVIEW_MEMORY_BYTES || pixel_count > MAX_PREVIEW_MEMORY_BYTES {
        return Err(PreviewFrameError::MemoryBoundExceeded {
            required_bytes,
            limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFrame {
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub pixels: Arc<[u8]>,
}

impl PreviewFrame {
    pub fn from_compact(
        sequence: u64,
        sensor_clock_us: u64,
        pixels: impl Into<Arc<[u8]>>,
        width: u32,
        height: u32,
        sensor_width: u32,
        sensor_height: u32,
    ) -> Result<Self, PreviewFrameError> {
        let sensor =
            SensorGeometry::new_bounded(sensor_width, sensor_height, PREVIEW_SENSOR_BOUNDS)
                .map_err(FrameGeometryError::Sensor)?;
        let geometry = FrameGeometry::from_sensor(sensor, width, height)?;
        let pixels: Arc<[u8]> = pixels.into();
        geometry.validate_pixels(pixels.len())?;
        validate_preview_memory_bytes(pixels.len())?;
        let mut positive_count = 0_u64;
        let mut negative_count = 0_u64;
        for &pixel in pixels.iter() {
            match pixel {
                1 => positive_count = positive_count.saturating_add(1),
                2 => negative_count = negative_count.saturating_add(1),
                _ => {}
            }
        }
        Ok(Self {
            sequence,
            sensor_clock_us,
            positive_count,
            negative_count,
            width: geometry.width(),
            height: geometry.height(),
            sensor_width: geometry.sensor().width(),
            sensor_height: geometry.sensor().height(),
            pixels,
        })
    }

    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }

    pub fn aspect_ratio(&self) -> f32 {
        if self.width == 0 || self.height == 0 {
            return PREVIEW_DEFAULT_ASPECT_RATIO;
        }
        self.width as f32 / self.height as f32
    }

    pub fn rgba_pixels(&self) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(
            self.pixels
                .len()
                .saturating_mul(PREVIEW_RGBA_BYTES_PER_PIXEL),
        );
        for &pixel in self.pixels.iter() {
            rgba.extend_from_slice(&preview_palette_rgba(pixel));
        }
        rgba
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::MAX_NATIVE_PREVIEW_EDGE;

    #[test]
    fn compact_frames_validate_geometry_and_preserve_palette_counts() {
        let pixels = vec![0, 1, 2, 1, 255, 0, 2, 1];
        let frame = PreviewFrame::from_compact(9, 900, pixels.clone(), 4, 2, 4, 2)
            .expect("valid compact frame");
        assert_eq!(frame.sequence, 9);
        assert_eq!(frame.sensor_clock_us, 900);
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.sensor_width, 4);
        assert_eq!(frame.sensor_height, 2);
        assert_eq!((frame.positive_count, frame.negative_count), (3, 2));
        assert_eq!(frame.byte_len(), 8);
        assert_eq!(frame.aspect_ratio(), 2.0);
        assert_eq!(frame.pixels.as_ref(), pixels.as_slice());
        assert_eq!(preview_palette_rgba(0), PREVIEW_BACKGROUND_RGBA);
        assert_eq!(preview_palette_rgba(1), PREVIEW_POSITIVE_RGBA);
        assert_eq!(preview_palette_rgba(2), PREVIEW_NEGATIVE_RGBA);
        assert_eq!(preview_palette_rgba(3), PREVIEW_BACKGROUND_RGBA);
        assert_eq!(
            frame.rgba_pixels(),
            vec![
                0, 0, 0, 255, 255, 205, 0, 255, 0, 184, 255, 255, 255, 205, 0, 255, 0, 0, 0, 255,
                0, 0, 0, 255, 0, 184, 255, 255, 255, 205, 0, 255,
            ]
        );
    }

    #[test]
    fn compact_frames_reject_invalid_geometry_pixel_lengths_and_memory_bounds() {
        let mismatch = PreviewFrame::from_compact(1, 10, vec![0], 2, 2, 2, 2)
            .expect_err("pixel count mismatch must be rejected");
        assert!(matches!(mismatch, PreviewFrameError::Geometry(_)));
        let source = std::error::Error::source(&mismatch);
        assert!(source.is_some());
        assert!(PreviewFrame::from_compact(2, 20, Vec::new(), 0, 1, 1, 1).is_err());
        assert!(PreviewFrame::from_compact(3, 30, Vec::new(), 1, 0, 1, 1).is_err());
        assert!(
            PreviewFrame::from_compact(
                4,
                40,
                vec![0; MAX_NATIVE_PREVIEW_EDGE as usize],
                MAX_NATIVE_PREVIEW_EDGE,
                1,
                MAX_NATIVE_PREVIEW_EDGE + 1,
                1,
            )
            .is_err()
        );
        assert!(
            PreviewFrame::from_compact(
                5,
                50,
                Vec::new(),
                MAX_NATIVE_PREVIEW_EDGE + 1,
                1,
                MAX_NATIVE_PREVIEW_EDGE + 1,
                1,
            )
            .is_err()
        );
        let oversized = MAX_PREVIEW_MEMORY_BYTES / PREVIEW_RGBA_BYTES_PER_PIXEL + 1;
        assert!(matches!(
            validate_preview_memory_bytes(oversized),
            Err(PreviewFrameError::MemoryBoundExceeded { .. })
        ));
        let max_valid = MAX_PREVIEW_MEMORY_BYTES / PREVIEW_RGBA_BYTES_PER_PIXEL;
        assert!(validate_preview_memory_bytes(max_valid).is_ok());
    }

    #[test]
    fn maximum_preview_edge_fits_inside_the_frame_and_memory_bounds() {
        let edge = MAX_NATIVE_PREVIEW_EDGE;
        let pixels = vec![2; edge as usize];
        let frame = PreviewFrame::from_compact(6, 60, pixels, edge, 1, edge, 1)
            .expect("maximum preview edge frame");
        assert_eq!(frame.negative_count, u64::from(edge));
        assert_eq!(frame.positive_count, 0);
        assert_eq!(
            frame.rgba_pixels().len(),
            edge as usize * PREVIEW_RGBA_BYTES_PER_PIXEL
        );
        assert!(frame.byte_len() <= MAX_PREVIEW_MEMORY_BYTES);
    }
}
