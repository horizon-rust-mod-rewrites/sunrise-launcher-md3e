//! Launcher settings including Material 3 Expressive theme preferences and i18n.

use crate::engine::EngineId;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
    /// Global environment variables applied to launched game clients and dedicated servers.
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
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
            env_vars: BTreeMap::new(),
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

/// Parses a single environment variable assignment into `(KEY, VALUE)`.
///
/// Supports common formats including:
/// - `RUST_LOG=debug`
/// - `RUST_LOG = "debug"`
/// - `$env.RUST_BACKTRACE = "1"` (Nushell)
/// - `$env:RUST_BACKTRACE = "1"` (PowerShell)
/// - `export RUST_LOG="debug"` / `set RUST_LOG=debug`
pub fn parse_env_assignment(input: &str) -> Result<(String, String)> {
    let mut trimmed = input.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Environment variable assignment cannot be empty");
    }

    if let Some(rest) = trimmed.strip_prefix("export ") {
        trimmed = rest.trim_start();
    } else if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("set ") {
        trimmed = trimmed[4..].trim_start();
    }

    let (raw_key, raw_val) = trimmed.split_once('=').ok_or_else(|| {
        anyhow::anyhow!(
            r#"Expected KEY=VALUE (e.g. RUST_LOG = "debug" or $env.RUST_BACKTRACE = "1")"#
        )
    })?;

    let mut key = raw_key.trim();
    if let Some(rest) = key
        .strip_prefix("$env.")
        .or_else(|| key.strip_prefix("$env:"))
        .or_else(|| key.strip_prefix("$ENV."))
        .or_else(|| key.strip_prefix("$ENV:"))
    {
        key = rest.trim();
    }

    if key.is_empty()
        || key.starts_with(|c: char| c.is_ascii_digit())
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        anyhow::bail!(
            "Invalid environment variable name '{key}' (use letters, digits, and underscores)"
        );
    }

    let val_trimmed = raw_val.trim();
    let val = if val_trimmed.len() >= 2
        && ((val_trimmed.starts_with('"') && val_trimmed.ends_with('"'))
            || (val_trimmed.starts_with('\'') && val_trimmed.ends_with('\'')))
    {
        &val_trimmed[1..val_trimmed.len() - 1]
    } else {
        val_trimmed
    };

    Ok((key.to_string(), val.to_string()))
}

/// Parses one or more newline-separated environment variable assignments.
/// Blank lines and `#` comments are skipped.
pub fn parse_env_assignments(input: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        pairs.push(parse_env_assignment(trimmed)?);
    }
    if pairs.is_empty() {
        anyhow::bail!(
            r#"Enter an environment variable like RUST_LOG = "debug" or $env.RUST_BACKTRACE = "1""#
        );
    }
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_shell_env_assignments() {
        assert_eq!(
            parse_env_assignment("RUST_LOG=debug").unwrap(),
            ("RUST_LOG".into(), "debug".into())
        );
        assert_eq!(
            parse_env_assignment(r#"RUST_LOG = "debug""#).unwrap(),
            ("RUST_LOG".into(), "debug".into())
        );
        assert_eq!(
            parse_env_assignment(r#"$env.RUST_BACKTRACE = "1""#).unwrap(),
            ("RUST_BACKTRACE".into(), "1".into())
        );
        assert_eq!(
            parse_env_assignment("$env:RUST_LOG = 'trace'").unwrap(),
            ("RUST_LOG".into(), "trace".into())
        );
        assert_eq!(
            parse_env_assignment(r#"export WGPU_BACKEND="vulkan""#).unwrap(),
            ("WGPU_BACKEND".into(), "vulkan".into())
        );
        assert_eq!(
            parse_env_assignment("set RUST_BACKTRACE=full").unwrap(),
            ("RUST_BACKTRACE".into(), "full".into())
        );
        assert!(parse_env_assignment("NO_EQUALS_HERE").is_err());
        assert!(parse_env_assignment("1BAD_NAME=1").is_err());
        assert!(parse_env_assignment("BAD-NAME=1").is_err());
    }

    #[test]
    fn parses_multiline_env_assignments() {
        let parsed = parse_env_assignments(
            "# Rust debug logging\nRUST_LOG = \"debug\"\n\n$env.RUST_BACKTRACE = \"1\"\n",
        )
        .unwrap();
        assert_eq!(
            parsed,
            vec![
                ("RUST_LOG".into(), "debug".into()),
                ("RUST_BACKTRACE".into(), "1".into()),
            ]
        );
    }

    #[test]
    fn settings_json_without_env_vars_defaults_empty() {
        let json = r#"{
            "default_engine": "sunrise",
            "language": "system",
            "theme": {
                "preset": "Baseline",
                "mode": "Dark",
                "contrast": "Standard",
                "custom_seed_hex": null,
                "expressive_motion": true
            },
            "minecraft_install_dir": null,
            "close_launcher_on_play": false,
            "telemetry_enabled": false
        }"#;
        let parsed: LauncherSettings = serde_json::from_str(json).unwrap();
        assert!(parsed.env_vars.is_empty());
    }
}
