//! Decoupled mod, resource pack, shader pack, and data pack management with hashsum & VirusTotal support.

use crate::engine::EngineId;
use crate::security::{sha256_file, virustotal_file_url, virustotal_url_report};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModKind {
    NativeMod,
    ContentMod,
    ResourcePack,
    ShaderPack,
    DataPack,
}

impl ModKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NativeMod => "Native Rust Mod",
            Self::ContentMod => "Content Mod",
            Self::ResourcePack => "Resource Pack",
            Self::ShaderPack => "Shader Pack",
            Self::DataPack => "Data Pack",
        }
    }

    pub fn folder_name(self, engine: &EngineId) -> &'static str {
        match self {
            Self::NativeMod | Self::ContentMod => match engine.as_str() {
                "horizon" => "horizon-mods",
                _ => "sunrise-mods",
            },
            Self::ResourcePack => "resourcepacks",
            Self::ShaderPack => "shaderpacks",
            Self::DataPack => "datapacks",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub version: String,
    pub author: String,
    pub kind: ModKind,
    pub source: String,
    pub compatible_engines: Vec<EngineId>,
    pub enabled: bool,
    pub installed_path: Option<PathBuf>,
    pub download_url: Option<String>,
    #[serde(default)]
    pub icon_url: Option<String>,
    pub sha256: Option<String>,
    pub sha512: Option<String>,
    pub update_available: Option<String>,
}

impl ModEntry {
    /// Computes or returns the verified SHA-256 hashsum of this mod if installed locally.
    pub fn compute_local_sha256(&self) -> Result<Option<String>> {
        if let Some(hash) = &self.sha256 {
            return Ok(Some(hash.clone()));
        }
        if let Some(path) = &self.installed_path
            && path.is_file()
        {
            return Ok(Some(sha256_file(path)?));
        }
        Ok(None)
    }

    /// Generates a safe, verified VirusTotal scan/report URL for this mod:
    /// prefers the local/known SHA-256 file hash (`gui/file/<sha256>`), or falls back
    /// to a VirusTotal URL report (`gui/url/<sha256_of_url>`) for remote entries.
    pub fn virustotal_scan_url(&self) -> Result<String> {
        if let Some(hash) = self.compute_local_sha256()? {
            return virustotal_file_url(&hash);
        }
        if let Some(url) = &self.download_url {
            return virustotal_url_report(url);
        }
        anyhow::bail!(
            "Cannot build VirusTotal link for '{}': no local file hash or download URL available",
            self.name
        )
    }
}

/// Pluggable registry/search provider (e.g., Sunrise Registry, Horizon Registry, Modrinth Packs).
pub trait ModProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn supported_kinds(&self) -> Vec<ModKind>;
    /// Returns strictly offline curated entries without performing any network requests.
    fn curated_catalog(&self) -> Vec<ModEntry> {
        Vec::new()
    }
    fn search(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>>;
}

/// Enables or disables a locally installed mod or pack by toggling a `.disabled` suffix.
pub fn toggle_installed_mod(path: &Path) -> Result<PathBuf> {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid mod path: {}", path.display()))?;
    let next_name = if let Some(stripped) = fname.strip_suffix(".disabled") {
        stripped.to_string()
    } else {
        format!("{fname}.disabled")
    };
    let next_path = path.with_file_name(next_name);
    std::fs::rename(path, &next_path)?;
    Ok(next_path)
}

/// Removes an installed mod or pack from disk.
pub fn remove_installed_mod(path: &Path) -> Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Scans an instance directory for installed mods or packs of a given [`ModKind`],
/// computing SHA-256 checksums for files so hash checks and VirusTotal links work immediately.
pub fn scan_installed(instance_dir: &Path, engine: &EngineId, kind: ModKind) -> Vec<ModEntry> {
    scan_installed_with_hashes(instance_dir, engine, kind, true)
}

/// Scans installed mods/packs without eagerly SHA-256 hashing every file (hashes remain on demand).
pub fn scan_installed_metadata(instance_dir: &Path, engine: &EngineId, kind: ModKind) -> Vec<ModEntry> {
    scan_installed_with_hashes(instance_dir, engine, kind, false)
}

fn scan_installed_with_hashes(
    instance_dir: &Path,
    engine: &EngineId,
    kind: ModKind,
    compute_hashes: bool,
) -> Vec<ModEntry> {
    let folder = instance_dir.join(kind.folder_name(engine));
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut mods = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name.starts_with('.') {
            continue;
        }
        let enabled = !file_name.ends_with(".disabled");
        let clean_name = file_name
            .trim_end_matches(".disabled")
            .trim_end_matches(".smod")
            .trim_end_matches(".hmod")
            .trim_end_matches(".zip")
            .to_string();
        let sha256 = if compute_hashes && path.is_file() {
            sha256_file(&path).ok()
        } else {
            None
        };
        mods.push(ModEntry {
            id: clean_name.to_lowercase().replace(' ', "-"),
            name: clean_name,
            summary: format!("Installed in {}", folder.display()),
            version: "local".into(),
            author: "Local".into(),
            kind,
            source: "Local".into(),
            compatible_engines: vec![engine.clone()],
            enabled,
            installed_path: Some(path),
            download_url: None,
            icon_url: None,
            sha256,
            sha512: None,
            update_available: None,
        });
    }
    mods
}
