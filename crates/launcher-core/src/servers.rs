//! Dedicated server management (Sunrise & Horizon Rust) + Tailscale friends status.

use crate::engine::EngineId;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io::Write;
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

    /// Writes `eula.txt` and `server.toml` inside `self.server_dir` so `sunrise-server` uses
    /// the configured port, MOTD, game mode, difficulty, and offline `online_mode` setting.
    pub fn write_config_files(&self) -> Result<()> {
        std::fs::create_dir_all(&self.server_dir)?;
        std::fs::write(
            self.server_dir.join("eula.txt"),
            "# Agreed via Sunrise Launcher MD3E\neula=true\n",
        )?;
        let escaped_motd = self.settings.motd.replace('"', "\\\"");
        let toml = format!(
            "[server]\nport = {}\nmotd = \"{}\"\nmax_players = {}\nonline_mode = {}\npvp = {}\n\n[world]\ngame_mode = \"{}\"\ndifficulty = \"{}\"\nview_distance = {}\nsimulation_distance = {}\n",
            self.settings.port,
            escaped_motd,
            self.settings.max_players,
            self.settings.online_mode,
            self.settings.pvp,
            self.settings.game_mode.to_ascii_lowercase(),
            self.settings.difficulty.to_ascii_lowercase(),
            self.settings.view_distance,
            self.settings.simulation_distance,
        );
        std::fs::write(self.server_dir.join("server.toml"), toml)?;
        Ok(())
    }

    /// Zips the server world and configuration files into `<server_dir>/backups/`.
    pub fn backup_server(&mut self) -> Result<ServerBackup> {
        use std::io::Write;
        std::fs::create_dir_all(&self.server_dir)?;
        let backups_dir = self.server_dir.join("backups");
        std::fs::create_dir_all(&backups_dir)?;
        let ts = Utc::now().format("%Y-%m-%d_%H-%M-%S");
        let filename = format!("backup-{ts}.zip");
        let out_path = backups_dir.join(&filename);

        let file = std::fs::File::create(&out_path)?;
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        for name in ["server.toml", "eula.txt"] {
            let p = self.server_dir.join(name);
            if p.is_file() {
                zip.start_file(name, opts)?;
                zip.write_all(&std::fs::read(&p)?)?;
            }
        }
        let world_dir = self.server_dir.join("world");
        if world_dir.is_dir() {
            zip_server_dir(&mut zip, &self.server_dir, &world_dir, opts)?;
        }
        zip.finish()?;

        let size_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        let entry = ServerBackup {
            filename,
            created_at: Utc::now(),
            size_bytes,
        };
        self.backups.insert(0, entry.clone());
        let keep = self.settings.backups_to_keep as usize;
        if keep > 0 && self.backups.len() > keep {
            for old in self.backups.drain(keep..) {
                let _ = std::fs::remove_file(backups_dir.join(&old.filename));
            }
        }
        Ok(entry)
    }
}

fn zip_server_dir<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    base: &Path,
    dir: &Path,
    opts: zip::write::SimpleFileOptions,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            zip_server_dir(zip, base, &p, opts)?;
        } else if ft.is_file() {
            let rel = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            zip.start_file(rel, opts)?;
            zip.write_all(&std::fs::read(&p)?)?;
        }
    }
    Ok(())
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
