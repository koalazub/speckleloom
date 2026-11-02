#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
pub fn aspect_fit(
    source_width: u32,
    source_height: u32,
    bounds_width: f32,
    bounds_height: f32,
) -> Option<FitRect> {
    if source_width == 0 || source_height == 0 || bounds_width <= 0.0 || bounds_height <= 0.0 {
        return None;
    }
    let scale = (bounds_width / source_width as f32).min(bounds_height / source_height as f32);
    let width = source_width as f32 * scale;
    let height = source_height as f32 * scale;
    Some(FitRect {
        x: (bounds_width - width) / 2.0,
        y: (bounds_height - height) / 2.0,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_is_centered_and_preserves_aspect() {
        let fit = aspect_fit(16, 9, 900.0, 600.0).unwrap();
        assert!((fit.x - 0.0).abs() < 0.01);
        assert!((fit.y - 46.875).abs() < 0.01);
        assert!((fit.width - 900.0).abs() < 0.01);
        assert!((fit.height - 506.25).abs() < 0.01);
        assert!(aspect_fit(0, 1, 1.0, 1.0).is_none());
    }
}
