use crate::process_supervisor::PreviewFrame;
use std::sync::Arc;

pub const MAX_RETAINED_TEXTURES: usize = 2;

#[derive(Default)]
pub struct PreviewTextureKeeper {
    displayed: Option<Arc<PreviewFrame>>,
    retiring: Option<Arc<PreviewFrame>>,
    retirement_scheduled: bool,
}

impl PreviewTextureKeeper {
    pub fn target_for_paint(
        &self,
        requested: Option<&Arc<PreviewFrame>>,
    ) -> Option<Arc<PreviewFrame>> {
        if self.retiring.is_some() {
            self.displayed.clone()
        } else {
            requested.cloned()
        }
    }

    pub fn record_painted(
        &mut self,
        frame: Option<Arc<PreviewFrame>>,
    ) -> Option<Arc<PreviewFrame>> {
        if self.retiring.is_some() {
            return None;
        }
        let is_displayed = match (self.displayed.as_ref(), frame.as_ref()) {
            (Some(displayed), Some(frame)) => Arc::ptr_eq(displayed, frame),
            (None, None) => true,
            _ => false,
        };
        if is_displayed {
            return None;
        }
        let retired = std::mem::replace(&mut self.displayed, frame);
        self.retiring = retired.clone();
        self.retirement_scheduled = false;
        debug_assert!(self.retained_texture_count() <= MAX_RETAINED_TEXTURES);
        retired
    }

    pub fn schedule_retirement(&mut self) -> Option<Arc<PreviewFrame>> {
        if self.retirement_scheduled {
            return None;
        }
        let frame = self.retiring.clone()?;
        self.retirement_scheduled = true;
        Some(frame)
    }

    pub fn complete_retirement(&mut self, frame: &Arc<PreviewFrame>, dropped: bool) {
        if self
            .retiring
            .as_ref()
            .is_some_and(|retiring| Arc::ptr_eq(retiring, frame))
        {
            self.retirement_scheduled = false;
            if dropped {
                self.retiring = None;
            }
        }
        debug_assert!(self.retained_texture_count() <= MAX_RETAINED_TEXTURES);
    }

    pub fn retained_texture_count(&self) -> usize {
        usize::from(self.displayed.is_some()) + usize::from(self.retiring.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_RETAINED_TEXTURES, PreviewTextureKeeper};
    use crate::process_supervisor::PreviewFrame;
    use gpui::RenderImage;
    use std::sync::Arc;

    fn frame(sequence: u64) -> Arc<PreviewFrame> {
        Arc::new(PreviewFrame {
            width: 1,
            height: 1,
            sequence,
            sensor_clock_us: sequence,
            pixels: vec![0],
            image: Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        })
    }

    #[test]
    fn replacements_pause_resume_and_hidden_preview_remain_bounded() {
        let mut keeper = PreviewTextureKeeper::default();
        let first = frame(1);
        let second = frame(2);
        let third = frame(3);

        assert!(keeper.record_painted(Some(first.clone())).is_none());
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&first)).unwrap(),
            &first
        ));
        assert!(keeper.record_painted(Some(first.clone())).is_none());
        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&second)).unwrap(),
            &second
        ));
        assert!(Arc::ptr_eq(
            &keeper.record_painted(Some(second.clone())).unwrap(),
            &first
        ));
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&third)).unwrap(),
            &second
        ));
        assert!(keeper.record_painted(Some(second.clone())).is_none());

        let retired = keeper.schedule_retirement().unwrap();
        assert!(keeper.schedule_retirement().is_none());
        keeper.complete_retirement(&retired, false);
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        assert!(Arc::ptr_eq(&keeper.schedule_retirement().unwrap(), &first));
        keeper.complete_retirement(&first, true);
        assert_eq!(keeper.retained_texture_count(), 1);

        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&third)).unwrap(),
            &third
        ));
        assert!(Arc::ptr_eq(
            &keeper.record_painted(Some(third.clone())).unwrap(),
            &second
        ));
        keeper.complete_retirement(&second, true);
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(Arc::ptr_eq(&keeper.record_painted(None).unwrap(), &third));
        keeper.complete_retirement(&third, true);
        assert_eq!(keeper.retained_texture_count(), 0);
    }

    #[test]
    fn current_frame_survives_retirement_attempt_until_drop_succeeds() {
        let mut keeper = PreviewTextureKeeper::default();
        let current = frame(1);
        keeper.record_painted(Some(current.clone()));

        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&current)).unwrap(),
            &current
        ));
        assert!(keeper.record_painted(Some(current.clone())).is_none());
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(keeper.schedule_retirement().is_none());
    }
}
