//! Decoupled mod, resource pack, shader pack, and data pack management.

use crate::engine::EngineId;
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
    pub update_available: Option<String>,
}

/// Pluggable registry/search provider (e.g., Sunrise Registry, Horizon Registry, Modrinth Packs).
pub trait ModProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn supported_kinds(&self) -> Vec<ModKind>;
    fn search(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>>;
}

/// Scans an instance directory for installed mods or packs of a given [`ModKind`].
pub fn scan_installed(instance_dir: &Path, engine: &EngineId, kind: ModKind) -> Vec<ModEntry> {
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
            .trim_end_matches(".zip")
            .to_string();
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
            update_available: None,
        });
    }
    mods
}
