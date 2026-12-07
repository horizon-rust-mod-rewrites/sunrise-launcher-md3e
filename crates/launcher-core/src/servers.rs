//! Dedicated server management (Sunrise & Horizon Rust) + Tailscale friends status.

use crate::engine::EngineId;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerStatus {
    #[default]
    Stopped,
    Starting,
    Running,
    Crashed,
}

impl ServerStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Crashed => "Crashed",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerSettings {
    pub motd: String,
    pub game_mode: String,
    pub difficulty: String,
    pub pvp: bool,
    pub max_players: u32,
    pub view_distance: u32,
    pub simulation_distance: u32,
    pub port: u16,
    /// Offline-first: online-mode is false by default so Microsoft accounts are not required.
    pub online_mode: bool,
    pub friends_only: bool,
    pub run_in_background: bool,
    pub auto_backup: bool,
    pub backups_to_keep: u32,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            motd: "A Sunrise MD3E Server".into(),
            game_mode: "Survival".into(),
            difficulty: "Normal".into(),
            pvp: true,
            max_players: 20,
            view_distance: 12,
            simulation_distance: 10,
            port: 25565,
            online_mode: false,
            friends_only: true,
            run_in_background: false,
            auto_backup: true,
            backups_to_keep: 5,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerBackup {
    pub filename: String,
    pub created_at: DateTime<Utc>,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManagedServer {
    pub id: String,
    pub name: String,
    pub engine: EngineId,
    pub server_dir: PathBuf,
    pub status: ServerStatus,
    pub settings: ServerSettings,
    pub operators: Vec<String>,
    pub whitelist: Vec<String>,
    pub banned: Vec<String>,
    pub online_players: Vec<String>,
    pub tps: f32,
    pub mspt: f32,
    pub ram_mb: u64,
    pub backups: Vec<ServerBackup>,
}

impl ManagedServer {
    pub fn new(name: impl Into<String>, engine: EngineId, data_root: &Path) -> Self {
        let name = name.into();
        let id = format!("srv-{}", &Uuid::new_v4().to_string()[..8]);
        let server_dir = data_root.join("servers").join(&id);
        Self {
            id,
            name,
            engine,
            server_dir,
            status: ServerStatus::Stopped,
            settings: ServerSettings::default(),
            operators: Vec::new(),
            whitelist: Vec::new(),
            banned: Vec::new(),
            online_players: Vec::new(),
            tps: 20.0,
            mspt: 0.0,
            ram_mb: 0,
            backups: Vec::new(),
        }
    }

    pub fn join_address(&self) -> String {
        format!("127.0.0.1:{}", self.settings.port)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ServerStore {
    pub servers: Vec<ManagedServer>,
}

impl ServerStore {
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
