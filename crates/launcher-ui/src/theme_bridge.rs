//! Bridges decoupled [`launcher_core::settings::ThemeSettings`] to `gpui-kit-material` schemes.

use gpui_kit_material::color::Scheme;
use gpui_kit_material::color::themes::{Contrast, ThemeId, ThemeMode};
use launcher_core::settings::{AppearanceMode, ContrastLevel, ThemeSettings};

pub const PRESET_OPTIONS: &[(&str, &str)] = &[
    ("Baseline", "Baseline"),
    ("Sunrise", "Sunrise (Sunset)"),
    ("Horizon", "Horizon (Ocean)"),
    ("Expressive", "Expressive"),
    ("Forest", "Forest"),
    ("Vibrant", "Vibrant"),
    ("Monochrome", "Monochrome"),
];

pub fn theme_id_from_preset(preset: &str) -> ThemeId {
    match preset.trim().to_ascii_lowercase().as_str() {
        "sunrise" | "sunset" => ThemeId::Sunset,
        "horizon" | "ocean" => ThemeId::Ocean,
        "forest" => ThemeId::Forest,
        "expressive" => ThemeId::Expressive,
        "vibrant" => ThemeId::Vibrant,
        "monochrome" => ThemeId::Monochrome,
        "desert" => ThemeId::Desert,
        "spring" => ThemeId::Spring,
        "summer" => ThemeId::Summer,
        "autumn" => ThemeId::Autumn,
        "rainbow" => ThemeId::Rainbow,
        "neutral" => ThemeId::Neutral,
        _ => ThemeId::Baseline,
    }
}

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
    theme_id_from_preset(&settings.preset).scheme(mode, contrast)
}
