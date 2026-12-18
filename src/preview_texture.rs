use crate::process_supervisor::PreviewFrame;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

struct CachedPreviewImage {
    frame: Weak<PreviewFrame>,
    image: Arc<gpui::RenderImage>,
}

fn legacy_image_cache() -> &'static Mutex<HashMap<usize, CachedPreviewImage>> {
    static CACHE: OnceLock<Mutex<HashMap<usize, CachedPreviewImage>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn legacy_render_image(frame: &Arc<PreviewFrame>) -> Option<Arc<gpui::RenderImage>> {
    let key = Arc::as_ptr(frame) as usize;
    let manifest = Arc::downgrade(frame);
    let mut cache = match legacy_image_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    cache.retain(|_, entry| entry.frame.strong_count() > 0);
    if let Some(entry) = cache.get(&key)
        && entry.frame.ptr_eq(&manifest)
    {
        return Some(Arc::clone(&entry.image));
    }
    let pixels = frame.rgba_pixels();
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, pixels)?;
    let image = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)]));
    cache.insert(
        key,
        CachedPreviewImage {
            frame: manifest,
            image: Arc::clone(&image),
        },
    );
    Some(image)
}

pub(crate) fn forget_legacy_render_image(frame: &Arc<PreviewFrame>) {
    let key = Arc::as_ptr(frame) as usize;
    let manifest = Arc::downgrade(frame);
    let mut cache = match legacy_image_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(entry) = cache.get(&key)
        && entry.frame.ptr_eq(&manifest)
    {
        cache.remove(&key);
    }
}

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
    use super::{
        MAX_RETAINED_TEXTURES, PreviewFrame, forget_legacy_render_image, legacy_render_image,
        PreviewTextureKeeper,
    };
    use std::sync::Arc;

    fn frame(sequence: u64) -> Arc<PreviewFrame> {
        Arc::new(
            PreviewFrame::from_compact(sequence, sequence, vec![0], 1, 1, 1, 1)
                .expect("preview texture frame fixture"),
        )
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

    #[test]
    fn legacy_adapter_caches_rendered_image_and_releases_it_on_retirement() {
        let frame = Arc::new(
            PreviewFrame::from_compact(7, 70, vec![0, 1, 2, 3], 4, 1, 4, 1)
                .expect("legacy adapter frame fixture"),
        );
        let first = legacy_render_image(&frame).expect("legacy render image");
        let second = legacy_render_image(&frame).expect("cached legacy render image");
        assert!(Arc::ptr_eq(&first, &second));
        let bytes = second.as_bytes(0).expect("legacy render image bytes");
        assert_eq!(
            bytes,
            &[
                0, 0, 0, 255, 255, 205, 0, 255, 0, 184, 255, 255, 0, 0, 0, 255,
            ]
        );
        assert_eq!(second.size(0).width.0, 4);
        assert_eq!(second.size(0).height.0, 1);
        forget_legacy_render_image(&frame);
        assert!(!Arc::ptr_eq(
            &first,
            &legacy_render_image(&frame).expect("rebuilt legacy render image"),
        ));
        forget_legacy_render_image(&frame);
    }
}
