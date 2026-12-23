pub const PREVIEW_BACKGROUND_RGBA: [u8; 4] = [0, 0, 0, 255];
pub const PREVIEW_POSITIVE_RGBA: [u8; 4] = [255, 205, 0, 255];
pub const PREVIEW_NEGATIVE_RGBA: [u8; 4] = [0, 184, 255, 255];
pub const PREVIEW_PALETTE: [[u8; 4]; 3] = [
    PREVIEW_BACKGROUND_RGBA,
    PREVIEW_POSITIVE_RGBA,
    PREVIEW_NEGATIVE_RGBA,
];

pub const fn preview_palette_rgba(pixel: u8) -> [u8; 4] {
    match pixel {
        1 => PREVIEW_POSITIVE_RGBA,
        2 => PREVIEW_NEGATIVE_RGBA,
        _ => PREVIEW_BACKGROUND_RGBA,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_maps_compact_codes_to_rgba_constants() {
        assert_eq!(preview_palette_rgba(0), PREVIEW_BACKGROUND_RGBA);
        assert_eq!(preview_palette_rgba(1), PREVIEW_POSITIVE_RGBA);
        assert_eq!(preview_palette_rgba(2), PREVIEW_NEGATIVE_RGBA);
        assert_eq!(preview_palette_rgba(255), PREVIEW_BACKGROUND_RGBA);
        assert_eq!(
            PREVIEW_PALETTE,
            [
                PREVIEW_BACKGROUND_RGBA,
                PREVIEW_POSITIVE_RGBA,
                PREVIEW_NEGATIVE_RGBA
            ]
        );
    }
}
