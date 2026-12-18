use rune::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Secondary,
    Danger,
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

    pub fn color(value: u32) -> Color {
        Color::srgb(value)
    }
}
