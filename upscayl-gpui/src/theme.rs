//! Claude-style palettes (warm neutrals, serif headings) with blue in place of Claude's orange.
use std::cell::Cell;

use crate::settings::Theme;

pub struct Palette {
    pub bg: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub hover: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_soft: u32,
    pub on_accent: u32,
    pub danger: u32,
    pub danger_soft: u32,
    pub scrim: u32,
}

pub const DARK: Palette = Palette {
    bg: 0x262624,
    sidebar: 0x1f1e1d,
    surface: 0x30302e,
    hover: 0x3a3a37,
    border: 0x3e3e3a,
    text: 0xf5f4ef,
    muted: 0x9b9890,
    accent: 0x4a86e8,
    accent_hover: 0x5c95f0,
    accent_soft: 0x24344d,
    on_accent: 0xffffff,
    danger: 0xe5534b,
    danger_soft: 0x3d2523,
    scrim: 0x0000_0099,
};

pub const LIGHT: Palette = Palette {
    bg: 0xfaf9f5,
    sidebar: 0xf0eee6,
    surface: 0xffffff,
    hover: 0xe8e6dc,
    border: 0xdedcd1,
    text: 0x1f1e1d,
    muted: 0x73726c,
    accent: 0x2f6fd6,
    accent_hover: 0x3d7de3,
    accent_soft: 0xdce8fb,
    on_accent: 0xffffff,
    danger: 0xc9372f,
    danger_soft: 0xfbe4e2,
    scrim: 0x1f1e_1d66,
};

pub const SERIF: &str = "Georgia";
pub const SANS: &str = "Segoe UI";

thread_local! {
    // UI is single-threaded; render reads this instead of threading a palette through every helper.
    static LIGHT_MODE: Cell<bool> = const { Cell::new(false) };
}

pub fn set(theme: Theme) {
    LIGHT_MODE.with(|m| m.set(theme == Theme::Light));
}

pub fn pal() -> &'static Palette {
    if LIGHT_MODE.with(|m| m.get()) {
        &LIGHT
    } else {
        &DARK
    }
}
