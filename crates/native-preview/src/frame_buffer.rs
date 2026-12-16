use std::time::Instant;

use native_stream_types::NativePreviewFrame;

use crate::slot::RetainedBytes;

pub struct PreviewFrameBuffer {
    frame: NativePreviewFrame,
}

pub(crate) struct PreviewFrameMetadata {
    pub(crate) sequence: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) sensor_width: u32,
    pub(crate) sensor_height: u32,
    pub(crate) sensor_clock_us: u64,
    pub(crate) received_at: Instant,
}

impl PreviewFrameBuffer {
    pub fn new() -> Self {
        Self {
            frame: NativePreviewFrame {
                sequence: 0,
                width: 0,
                height: 0,
                sensor_width: 0,
                sensor_height: 0,
                sensor_clock_us: 0,
                received_at: Instant::now(),
                pixels: Vec::new(),
            },
        }
    }

    pub fn frame(&self) -> &NativePreviewFrame {
        &self.frame
    }

    pub fn retained_bytes(&self) -> usize {
        RetainedBytes::retained_bytes(&self.frame)
    }

    pub(crate) fn pixels_mut(&mut self) -> &mut Vec<u8> {
        &mut self.frame.pixels
    }

    pub(crate) fn commit(&mut self, metadata: PreviewFrameMetadata) {
        self.frame.sequence = metadata.sequence;
        self.frame.width = metadata.width;
        self.frame.height = metadata.height;
        self.frame.sensor_width = metadata.sensor_width;
        self.frame.sensor_height = metadata.sensor_height;
        self.frame.sensor_clock_us = metadata.sensor_clock_us;
        self.frame.received_at = metadata.received_at;
    }

    #[cfg(test)]
    pub(crate) fn with_pixels_for_test(pixels: Vec<u8>) -> Self {
        let mut buffer = Self::new();
        buffer.frame.pixels = pixels;
        buffer
    }
}

impl Default for PreviewFrameBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl RetainedBytes for PreviewFrameBuffer {
    fn retained_bytes(&self) -> usize {
        PreviewFrameBuffer::retained_bytes(self)
    }
}
