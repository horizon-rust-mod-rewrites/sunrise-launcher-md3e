//! Launcher settings including Material 3 Expressive theme preferences and i18n.

use crate::engine::EngineId;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppearanceMode {
    Light,
    #[default]
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContrastLevel {
    #[default]
    Standard,
    Medium,
    High,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThemeSettings {
    /// Material 3 Expressive theme preset name (e.g., `"Baseline"`, `"Sunrise"`, `"Horizon"`).
    pub preset: String,
    pub mode: AppearanceMode,
    pub contrast: ContrastLevel,
    pub custom_seed_hex: Option<String>,
    pub expressive_motion: bool,
}

impl Default for ThemeSettings {
    fn default() -> Self {
        Self {
            preset: "Baseline".into(),
            mode: AppearanceMode::Dark,
            contrast: ContrastLevel::Standard,
            custom_seed_hex: None,
            expressive_motion: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LauncherSettings {
    pub default_engine: EngineId,
    pub language: String,
    pub theme: ThemeSettings,
    pub minecraft_install_dir: Option<PathBuf>,
    pub close_launcher_on_play: bool,
    pub telemetry_enabled: bool,
    #[serde(default)]
    pub github_token: Option<String>,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            default_engine: EngineId::new("sunrise"),
            language: "system".into(),
            theme: ThemeSettings::default(),
            minecraft_install_dir: None,
            close_launcher_on_play: false,
            telemetry_enabled: false,
            github_token: None,
        }
    }
}

impl LauncherSettings {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
