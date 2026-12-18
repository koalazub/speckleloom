use crate::process_supervisor::PreviewFrame;
use std::sync::Arc;

#[cfg(test)]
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
    }

    #[cfg(test)]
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
            &keeper
                .target_for_paint(Some(&first))
                .expect("preview texture keeper state"),
            &first
        ));
        assert!(keeper.record_painted(Some(first.clone())).is_none());
        assert!(Arc::ptr_eq(
            &keeper
                .target_for_paint(Some(&second))
                .expect("preview texture keeper state"),
            &second
        ));
        assert!(Arc::ptr_eq(
            &keeper
                .record_painted(Some(second.clone()))
                .expect("preview texture keeper state"),
            &first
        ));
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        assert!(Arc::ptr_eq(
            &keeper
                .target_for_paint(Some(&third))
                .expect("preview texture keeper state"),
            &second
        ));
        assert!(keeper.record_painted(Some(second.clone())).is_none());

        let retired = keeper
            .schedule_retirement()
            .expect("preview texture keeper state");
        assert!(keeper.schedule_retirement().is_none());
        keeper.complete_retirement(&retired, false);
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        assert!(Arc::ptr_eq(
            &keeper
                .schedule_retirement()
                .expect("preview texture keeper state"),
            &first
        ));
        keeper.complete_retirement(&first, true);
        assert_eq!(keeper.retained_texture_count(), 1);

        assert!(Arc::ptr_eq(
            &keeper
                .target_for_paint(Some(&third))
                .expect("preview texture keeper state"),
            &third
        ));
        assert!(Arc::ptr_eq(
            &keeper
                .record_painted(Some(third.clone()))
                .expect("preview texture keeper state"),
            &second
        ));
        keeper.complete_retirement(&second, true);
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(Arc::ptr_eq(
            &keeper
                .record_painted(None)
                .expect("preview texture keeper state"),
            &third
        ));
        keeper.complete_retirement(&third, true);
        assert_eq!(keeper.retained_texture_count(), 0);
    }

    #[test]
    fn an_unscheduled_retirement_keeps_the_frame_until_an_explicit_completion() {
        let mut keeper = PreviewTextureKeeper::default();
        let first = frame(1);
        let second = frame(2);
        keeper.record_painted(Some(first.clone()));
        let retired = keeper
            .record_painted(Some(second.clone()))
            .expect("preview texture keeper state");

        assert!(Arc::ptr_eq(&retired, &first));
        assert_eq!(keeper.retained_texture_count(), MAX_RETAINED_TEXTURES);
        keeper.complete_retirement(&retired, true);
        assert_eq!(keeper.retained_texture_count(), 1);
        assert!(Arc::ptr_eq(
            &keeper
                .target_for_paint(Some(&second))
                .expect("preview texture keeper state"),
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
