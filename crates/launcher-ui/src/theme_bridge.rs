//! Bridges decoupled [`launcher_core::settings::ThemeSettings`] to `gpui-kit-material` schemes.

use gpui_kit_material::color::Scheme;
use gpui_kit_material::color::themes::{Contrast, ThemeId, ThemeMode};
use launcher_core::settings::{AppearanceMode, ContrastLevel, ThemeSettings};

pub fn scheme_from_settings(settings: &ThemeSettings) -> Scheme {
    let mode = match settings.mode {
        AppearanceMode::Light => ThemeMode::Light,
        AppearanceMode::Dark => ThemeMode::Dark,
    };
    let contrast = match settings.contrast {
        ContrastLevel::Standard => Contrast::Standard,
        ContrastLevel::Medium => Contrast::Medium,
        ContrastLevel::High => Contrast::High,
    };
    ThemeId::Baseline.scheme(mode, contrast)
}
