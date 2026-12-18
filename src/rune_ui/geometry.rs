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
