use rune::Color;

use crate::rune_ui::tokens::UiThemeMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: u32,
    pub surface: u32,
    pub inset: u32,
    pub text: u32,
    pub secondary: u32,
    pub border: u32,
    pub control_border: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub danger: u32,
    pub on_danger: u32,
    pub warning: u32,
    pub on_warning: u32,
    pub success: u32,
    pub disabled: u32,
    pub disabled_text: u32,
    pub switch_knob: u32,
    pub switch_on: u32,
    pub event_on: u32,
    pub event_off: u32,
    pub overlay: u32,
}

impl Palette {
    pub const DARK: Self = Self {
        background: 0x15171b,
        surface: 0x202329,
        inset: 0x191c21,
        text: 0xf3f4f6,
        secondary: 0xb6bdc9,
        border: 0x414750,
        control_border: 0x7c8799,
        accent: 0x9bc3ff,
        on_accent: 0x10233e,
        danger: 0xffb5b5,
        on_danger: 0x2b0b0e,
        warning: 0xfcd34d,
        on_warning: 0x2b1b00,
        success: 0x86efac,
        disabled: 0x2b3038,
        disabled_text: 0x9aa3b1,
        switch_knob: 0xffffff,
        switch_on: 0x30d158,
        event_on: 0xffb800,
        event_off: 0x00cdff,
        overlay: 0xffd23c,
    };

    pub const LIGHT: Self = Self {
        background: 0xf1f3f6,
        surface: 0xffffff,
        inset: 0xf5f6f8,
        text: 0x19202b,
        secondary: 0x505b6c,
        border: 0xc9ced6,
        control_border: 0x7b8492,
        accent: 0x1755ac,
        on_accent: 0xffffff,
        danger: 0xa72732,
        on_danger: 0xffffff,
        warning: 0x92400e,
        on_warning: 0xffffff,
        success: 0x166534,
        disabled: 0xe5e8ed,
        disabled_text: 0x596476,
        switch_knob: 0xffffff,
        switch_on: 0x34c759,
        event_on: 0xb45309,
        event_off: 0x0369a1,
        overlay: 0x92400e,
    };

    pub fn for_dark(dark: bool) -> Self {
        if dark { Self::DARK } else { Self::LIGHT }
    }

    pub fn for_mode(system_dark: bool, mode: UiThemeMode) -> Self {
        Self::for_dark(mode.resolve_dark(system_dark))
    }

    pub fn color(value: u32) -> Color {
        Color::srgb(value)
    }

    pub fn color_with_alpha(value: u32, opacity: f32) -> Color {
        Color::srgb(value).alpha(opacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = ((color >> shift) & 255u32) as f64 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let a = luminance(a);
        let b = luminance(b);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn themes_map_to_the_correct_palette() {
        assert_ne!(Palette::LIGHT, Palette::DARK);
        assert_eq!(Palette::for_mode(false, UiThemeMode::Dark), Palette::DARK);
        assert_eq!(Palette::for_mode(true, UiThemeMode::Light), Palette::LIGHT);
        assert_eq!(Palette::for_mode(true, UiThemeMode::System), Palette::DARK);
        assert_eq!(
            Palette::for_mode(false, UiThemeMode::System),
            Palette::LIGHT
        );
        assert!(luminance(Palette::LIGHT.background) > luminance(Palette::DARK.background));
    }

    #[test]
    fn all_text_roles_have_readable_contrast_in_both_themes() {
        for palette in [Palette::LIGHT, Palette::DARK] {
            for background in [palette.background, palette.surface, palette.inset] {
                for foreground in [
                    palette.text,
                    palette.secondary,
                    palette.accent,
                    palette.danger,
                    palette.warning,
                    palette.success,
                ] {
                    assert!(
                        contrast(foreground, background) >= 4.5,
                        "text contrast {foreground:06x} on {background:06x}"
                    );
                }
            }
            assert!(contrast(palette.on_accent, palette.accent) >= 4.5);
            assert!(contrast(palette.on_danger, palette.danger) >= 4.5);
            assert!(contrast(palette.on_warning, palette.warning) >= 4.5);
            assert!(contrast(palette.disabled_text, palette.disabled) >= 4.5);
        }
    }

    #[test]
    fn enabled_control_boundaries_have_non_text_contrast_in_both_themes() {
        for palette in [Palette::LIGHT, Palette::DARK] {
            for background in [palette.background, palette.surface, palette.inset] {
                let ratio = contrast(palette.control_border, background);
                assert!(ratio >= 3.0, "control-boundary contrast is {ratio:.3}:1");
            }
            assert!(contrast(palette.on_accent, palette.accent) >= 3.0);
        }
    }

    #[test]
    fn polarity_and_overlay_roles_have_non_text_contrast_in_both_themes() {
        for palette in [Palette::LIGHT, Palette::DARK] {
            for background in [palette.background, palette.surface, palette.inset] {
                for (role, foreground) in [
                    ("event_on", palette.event_on),
                    ("event_off", palette.event_off),
                    ("overlay", palette.overlay),
                ] {
                    let ratio = contrast(foreground, background);
                    assert!(ratio >= 3.0, "{role} contrast is {ratio:.3}:1");
                }
            }
        }
    }
}
