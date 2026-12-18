#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub const MIN_ZOOM: f32 = 1.0;
pub const MAX_ZOOM: f32 = 16.0;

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

pub fn base_rect(
    source_width: u32,
    source_height: u32,
    bounds_width: f32,
    bounds_height: f32,
    fit_to_window: bool,
) -> Option<FitRect> {
    if fit_to_window {
        aspect_fit(source_width, source_height, bounds_width, bounds_height)
    } else if source_width == 0 || source_height == 0 || bounds_width <= 0.0 || bounds_height <= 0.0
    {
        None
    } else {
        Some(FitRect {
            x: 0.0,
            y: 0.0,
            width: bounds_width,
            height: bounds_height,
        })
    }
}

pub fn clamp_pan(
    base: FitRect,
    bounds_width: f32,
    bounds_height: f32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
) -> (f32, f32) {
    let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let width = base.width * zoom;
    let height = base.height * zoom;
    let max_x = (width - bounds_width).max(0.0) / 2.0;
    let max_y = (height - bounds_height).max(0.0) / 2.0;
    (pan_x.clamp(-max_x, max_x), pan_y.clamp(-max_y, max_y))
}

pub fn navigated_rect(
    base: FitRect,
    bounds_width: f32,
    bounds_height: f32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
) -> FitRect {
    let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let (pan_x, pan_y) = clamp_pan(base, bounds_width, bounds_height, zoom, pan_x, pan_y);
    let width = base.width * zoom;
    let height = base.height * zoom;
    FitRect {
        x: (bounds_width - width) / 2.0 + pan_x,
        y: (bounds_height - height) / 2.0 + pan_y,
        width,
        height,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

pub fn pan_for_cursor(
    base: FitRect,
    viewport: Viewport,
    current_zoom: f32,
    current_pan: (f32, f32),
    new_zoom: f32,
    cursor: (f32, f32),
) -> (f32, f32) {
    let current = navigated_rect(
        base,
        viewport.width,
        viewport.height,
        current_zoom,
        current_pan.0,
        current_pan.1,
    );
    let u = ((cursor.0 - current.x) / current.width).clamp(0.0, 1.0);
    let v = ((cursor.1 - current.y) / current.height).clamp(0.0, 1.0);
    let new_zoom = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let width = base.width * new_zoom;
    let height = base.height * new_zoom;
    let pan_x = cursor.0 - u * width - (viewport.width - width) / 2.0;
    let pan_y = cursor.1 - v * height - (viewport.height - height) / 2.0;
    clamp_pan(
        base,
        viewport.width,
        viewport.height,
        new_zoom,
        pan_x,
        pan_y,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_is_centered_and_preserves_aspect() -> Result<(), String> {
        let fit =
            aspect_fit(16, 9, 900.0, 600.0).ok_or_else(|| "valid 16:9 aspect fit".to_owned())?;
        assert!((fit.x - 0.0).abs() < 0.01);
        assert!((fit.y - 46.875).abs() < 0.01);
        assert!((fit.width - 900.0).abs() < 0.01);
        assert!((fit.height - 506.25).abs() < 0.01);
        assert!(aspect_fit(0, 1, 1.0, 1.0).is_none());
        assert!(aspect_fit(1, 1, 0.0, 1.0).is_none());
        Ok(())
    }

    #[test]
    fn zoom_keeps_the_cursor_anchor_and_clamps_pan_inside_the_image() -> Result<(), String> {
        let base =
            aspect_fit(100, 50, 1000.0, 1000.0).ok_or_else(|| "valid 2:1 aspect fit".to_owned())?;
        let centered = navigated_rect(base, 1000.0, 1000.0, 2.0, 0.0, 0.0);
        assert!((centered.width - 2000.0).abs() < 0.01);
        assert!((centered.height - 1000.0).abs() < 0.01);
        assert!((centered.x + 500.0).abs() < 0.01);
        assert!((centered.y).abs() < 0.01);

        let cursor = (100.0, 500.0);
        let (pan_x, pan_y) = pan_for_cursor(
            base,
            Viewport {
                width: 1000.0,
                height: 1000.0,
            },
            1.0,
            (0.0, 0.0),
            2.0,
            cursor,
        );
        let anchored = navigated_rect(base, 1000.0, 1000.0, 2.0, pan_x, pan_y);
        let u = (cursor.0 - anchored.x) / anchored.width;
        let v = (cursor.1 - anchored.y) / anchored.height;
        assert!((u - 0.1).abs() < 0.001, "{u}");
        assert!((v - 0.5).abs() < 0.001, "{v}");

        let clamped = navigated_rect(base, 1000.0, 1000.0, 2.0, 10_000.0, -10_000.0);
        assert!(clamped.x.abs() < 0.01);
        assert!(clamped.y.abs() < 0.01);

        let bounded = navigated_rect(base, 1000.0, 1000.0, 100.0, 0.0, 0.0);
        assert!((bounded.width - 16000.0).abs() < 0.01);
        Ok(())
    }

    #[test]
    fn fit_mode_stretches_to_bounds_and_zoom_stays_centered_at_one() -> Result<(), String> {
        let stretched = base_rect(100, 50, 400.0, 800.0, false)
            .ok_or_else(|| "valid aspect rect".to_owned())?;
        assert_eq!(
            stretched,
            FitRect {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 800.0
            }
        );
        let one = navigated_rect(stretched, 400.0, 800.0, 1.0, 100.0, -100.0);
        assert_eq!(one, stretched);
        assert_eq!(
            clamp_pan(stretched, 400.0, 800.0, 1.0, 10.0, 10.0),
            (0.0, 0.0)
        );
        assert!(base_rect(0, 50, 400.0, 800.0, false).is_none());
        Ok(())
    }
}
