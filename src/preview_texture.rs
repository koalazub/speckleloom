use crate::process_supervisor::PreviewFrame;
use std::sync::Arc;

pub const MAX_RETAINED_TEXTURES: usize = 2;

#[derive(Default)]
enum TextureRetention {
    #[default]
    Empty,
    Current(Arc<PreviewFrame>),
    Retiring {
        displayed: Option<Arc<PreviewFrame>>,
        retiring: Arc<PreviewFrame>,
        scheduled: bool,
    },
}

#[derive(Default)]
pub struct PreviewTextureKeeper {
    retention: TextureRetention,
}

impl PreviewTextureKeeper {
    pub fn target_for_paint(
        &self,
        requested: Option<&Arc<PreviewFrame>>,
    ) -> Option<Arc<PreviewFrame>> {
        match &self.retention {
            TextureRetention::Retiring { displayed, .. } => displayed.clone(),
            TextureRetention::Empty | TextureRetention::Current(_) => requested.cloned(),
        }
    }

    pub fn record_painted(
        &mut self,
        frame: Option<Arc<PreviewFrame>>,
    ) -> Option<Arc<PreviewFrame>> {
        let retention = std::mem::take(&mut self.retention);
        match retention {
            TextureRetention::Retiring {
                displayed,
                retiring,
                scheduled,
            } => {
                self.retention = TextureRetention::Retiring {
                    displayed,
                    retiring,
                    scheduled,
                };
                None
            }
            TextureRetention::Current(displayed) => {
                if frame
                    .as_ref()
                    .is_some_and(|frame| Arc::ptr_eq(&displayed, frame))
                {
                    self.retention = TextureRetention::Current(displayed);
                    return None;
                }
                self.retention = TextureRetention::Retiring {
                    displayed: frame,
                    retiring: Arc::clone(&displayed),
                    scheduled: false,
                };
                Some(displayed)
            }
            TextureRetention::Empty => {
                self.retention = frame.map_or(TextureRetention::Empty, TextureRetention::Current);
                None
            }
        }
    }

    pub fn schedule_retirement(&mut self) -> Option<Arc<PreviewFrame>> {
        let TextureRetention::Retiring {
            retiring,
            scheduled,
            ..
        } = &mut self.retention
        else {
            return None;
        };
        if *scheduled {
            return None;
        }
        *scheduled = true;
        Some(Arc::clone(retiring))
    }

    pub fn complete_retirement(&mut self, frame: &Arc<PreviewFrame>, dropped: bool) {
        let retention = std::mem::take(&mut self.retention);
        let TextureRetention::Retiring {
            displayed,
            retiring,
            scheduled,
        } = retention
        else {
            self.retention = retention;
            return;
        };
        if !Arc::ptr_eq(&retiring, frame) {
            self.retention = TextureRetention::Retiring {
                displayed,
                retiring,
                scheduled,
            };
            return;
        }
        self.retention = if dropped {
            displayed.map_or(TextureRetention::Empty, TextureRetention::Current)
        } else {
            TextureRetention::Retiring {
                displayed,
                retiring,
                scheduled: false,
            }
        };
        debug_assert!(self.retained_texture_count() <= MAX_RETAINED_TEXTURES);
    }

    pub fn retained_texture_count(&self) -> usize {
        match &self.retention {
            TextureRetention::Empty => 0,
            TextureRetention::Current(_) => 1,
            TextureRetention::Retiring { displayed, .. } => 1 + usize::from(displayed.is_some()),
        }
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
            sequence,
            sensor_clock_us: sequence,
            positive_count: 0,
            negative_count: 0,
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

    #[test]
    fn an_unscheduled_retirement_keeps_the_frame_until_an_explicit_completion() {
        let mut keeper = PreviewTextureKeeper::default();
        let first = frame(1);
        let second = frame(2);
        keeper.record_painted(Some(first.clone()));
        let retired = keeper.record_painted(Some(second.clone())).unwrap();

        assert!(Arc::ptr_eq(&retired, &first));
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        keeper.complete_retirement(&retired, true);
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(Arc::ptr_eq(
            &keeper.target_for_paint(Some(&second)).unwrap(),
            &second
        ));
        assert!(keeper.schedule_retirement().is_none());
    }

    #[test]
    fn a_different_frame_cannot_complete_the_scheduled_retirement() {
        let mut keeper = PreviewTextureKeeper::default();
        let first = frame(1);
        let second = frame(2);
        let unrelated = frame(3);
        keeper.record_painted(Some(first.clone()));
        keeper.record_painted(Some(second.clone()));

        assert!(keeper.schedule_retirement().is_some());
        keeper.complete_retirement(&unrelated, true);
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        assert!(
            keeper
                .target_for_paint(Some(&unrelated))
                .is_some_and(|frame| { Arc::ptr_eq(&frame, &second) })
        );
        assert!(keeper.schedule_retirement().is_none());
        keeper.complete_retirement(&first, true);
        assert_eq!(keeper.retained_texture_count(), 1);
    }
}
