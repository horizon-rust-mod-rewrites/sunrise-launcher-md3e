//! Pluggable game-engine abstraction (`Sunrise`, `Horizon Rust`, or custom engines).

use crate::builds::{BuildChannel, GameBuild};
use crate::instance::{Instance, LaunchOptions};
use crate::profile::LocalProfile;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Stable identifier for a game engine backend (e.g. `"sunrise"`, `"horizon"`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EngineId(pub String);

impl EngineId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for EngineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Capabilities advertised by an engine adapter so the UI and CLI adapt automatically.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineCapabilities {
    pub supports_native_rust_mods: bool,
    pub supports_content_mods: bool,
    pub supports_resource_packs: bool,
    pub supports_shader_packs: bool,
    pub supports_data_packs: bool,
    pub supports_dedicated_server: bool,
    pub supports_extras_toggle: bool,
    pub mod_file_extension: String,
}

/// Resolved command line ready to spawn a game client or dedicated server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaunchCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub working_dir: PathBuf,
    pub pre_launch_command: Option<String>,
    pub wrapper_command: Option<String>,
}

/// Strategy for preparing vanilla assets/sounds for an engine without Microsoft auth.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparePlan {
    pub engine: EngineId,
    pub build_version: String,
    pub source_minecraft_dir: Option<PathBuf>,
    pub target_assets_dir: PathBuf,
    pub steps: Vec<String>,
}

/// Trait implemented by every supported game engine (`engine-sunrise`, `engine-horizon`, ...).
pub trait EngineAdapter: Send + Sync {
    fn id(&self) -> EngineId;
    fn display_name(&self) -> &str;
    fn description(&self) -> &str;
    fn repository_url(&self) -> &str;
    fn default_data_subdir(&self) -> &str;
    fn capabilities(&self) -> EngineCapabilities;
    fn available_channels(&self) -> Vec<BuildChannel>;

    /// Returns known or cached releases for the requested channel.
    fn default_builds(&self) -> Vec<GameBuild>;

    /// Builds a resource preparation plan from a local Minecraft installation or cache.
    fn plan_prepare(
        &self,
        build: &GameBuild,
        minecraft_dir: Option<&Path>,
        data_root: &Path,
    ) -> PreparePlan;

    /// Constructs the client launch command for an instance and local offline profile.
    fn build_client_command(
        &self,
        instance: &Instance,
        build: &GameBuild,
        profile: &LocalProfile,
        options: &LaunchOptions,
        world_to_join: Option<&str>,
    ) -> Result<LaunchCommand>;

    /// Constructs the dedicated server command for a server directory.
    fn build_server_command(
        &self,
        server_dir: &Path,
        build: &GameBuild,
        port: u16,
    ) -> Result<LaunchCommand>;
}

/// Registry holding all active [`EngineAdapter`] implementations.
#[derive(Default)]
pub struct EngineRegistry {
    adapters: Vec<Arc<dyn EngineAdapter>>,
}

impl EngineRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, adapter: Arc<dyn EngineAdapter>) {
        let id = adapter.id();
        self.adapters.retain(|existing| existing.id() != id);
        self.adapters.push(adapter);
    }

    pub fn get(&self, id: &EngineId) -> Option<Arc<dyn EngineAdapter>> {
        self.adapters.iter().find(|a| a.id() == *id).cloned()
    }

    pub fn list(&self) -> &[Arc<dyn EngineAdapter>] {
        &self.adapters
    }

    pub fn default_engine(&self) -> Option<Arc<dyn EngineAdapter>> {
        self.adapters.first().cloned()
    }
}
