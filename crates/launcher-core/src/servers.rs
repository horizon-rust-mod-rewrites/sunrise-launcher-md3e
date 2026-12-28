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

    /// Writes `eula.txt`, `server.toml` (matching the exact upstream `horizon-server` /
    /// `sunrise-server` schema), and `server.properties` inside `self.server_dir`.
    pub fn write_config_files(&self) -> Result<()> {
        self.write_config_files_with_engine(None, None)
    }

    /// Writes `eula.txt`, `server.toml`, and `server.properties`, optionally recording the
    /// resolved engine binary and prepared resources directory under `[engine]`.
    pub fn write_config_files_with_engine(
        &self,
        engine_binary: Option<&Path>,
        resources_dir: Option<&Path>,
    ) -> Result<()> {
        std::fs::create_dir_all(&self.server_dir)?;
        std::fs::write(
            self.server_dir.join("eula.txt"),
            "# Agreed via Sunrise Launcher MD3E\neula=true\n",
        )?;

        let whitelist_enabled = self.settings.friends_only && !self.whitelist.is_empty();

        let mut server_tbl = toml::Table::new();
        server_tbl.insert("port".into(), toml::Value::Integer(i64::from(self.settings.port)));
        server_tbl.insert("motd".into(), toml::Value::String(self.settings.motd.clone()));
        server_tbl.insert(
            "max_players".into(),
            toml::Value::Integer(i64::from(self.settings.max_players)),
        );
        server_tbl.insert("online_mode".into(), toml::Value::Boolean(self.settings.online_mode));
        server_tbl.insert("whitelist".into(), toml::Value::Boolean(whitelist_enabled));
        server_tbl.insert(
            "view_distance".into(),
            toml::Value::Integer(i64::from(self.settings.view_distance)),
        );
        server_tbl.insert(
            "simulation_distance".into(),
            toml::Value::Integer(i64::from(self.settings.simulation_distance)),
        );

        let mut world_tbl = toml::Table::new();
        world_tbl.insert(
            "game_mode".into(),
            toml::Value::String(self.settings.game_mode.to_ascii_lowercase()),
        );
        world_tbl.insert(
            "difficulty".into(),
            toml::Value::String(self.settings.difficulty.to_ascii_lowercase()),
        );

        let mut props_tbl = toml::Table::new();
        props_tbl.insert("pvp".into(), toml::Value::Boolean(self.settings.pvp));

        let mut doc = toml::Table::new();
        doc.insert("server".into(), toml::Value::Table(server_tbl));
        doc.insert("world".into(), toml::Value::Table(world_tbl));
        doc.insert("properties".into(), toml::Value::Table(props_tbl));

        if engine_binary.is_some() || resources_dir.is_some() {
            let mut engine_tbl = toml::Table::new();
            if let Some(p) = engine_binary {
                engine_tbl.insert("path".into(), toml::Value::String(p.to_string_lossy().to_string()));
            }
            if let Some(r) = resources_dir {
                engine_tbl.insert(
                    "resources".into(),
                    toml::Value::String(r.to_string_lossy().to_string()),
                );
            }
            doc.insert("engine".into(), toml::Value::Table(engine_tbl));
        }

        let toml_text = toml::to_string_pretty(&doc)?;
        std::fs::write(self.server_dir.join("server.toml"), toml_text)?;

        let managed_props: [(&str, String); 10] = [
            ("server-port", self.settings.port.to_string()),
            ("motd", escape_java_properties_value(&self.settings.motd)),
            ("gamemode", self.settings.game_mode.to_ascii_lowercase()),
            ("difficulty", self.settings.difficulty.to_ascii_lowercase()),
            ("pvp", self.settings.pvp.to_string()),
            ("max-players", self.settings.max_players.to_string()),
            ("view-distance", self.settings.view_distance.to_string()),
            (
                "simulation-distance",
                self.settings.simulation_distance.to_string(),
            ),
            ("online-mode", self.settings.online_mode.to_string()),
            ("white-list", whitelist_enabled.to_string()),
        ];
        let props_path = self.server_dir.join("server.properties");
        let existing = std::fs::read_to_string(&props_path).ok();
        let props_text = merge_java_properties(existing.as_deref(), &managed_props);
        std::fs::write(props_path, props_text)?;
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

        for name in ["server.toml", "server.properties", "eula.txt"] {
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

fn parse_java_properties_key(line: &str) -> Option<String> {
    let trimmed = line.trim_start_matches([' ', '\t', '\u{000C}']);
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
        return None;
    }
    let mut key = String::new();
    let mut chars = trimmed.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                key.push(next);
            }
            continue;
        }
        if matches!(ch, '=' | ':' | ' ' | '\t' | '\u{000C}') {
            break;
        }
        key.push(ch);
    }
    if key.is_empty() { None } else { Some(key) }
}

fn ends_with_unescaped_backslash(line: &str) -> bool {
    let trailing = line.bytes().rev().take_while(|&b| b == b'\\').count();
    trailing % 2 == 1
}

fn merge_java_properties(existing: Option<&str>, managed: &[(&str, String)]) -> String {
    let Some(raw) = existing else {
        let mut out = String::from("# Generated by Sunrise Launcher MD3E\n");
        for (k, v) in managed {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
        return out;
    };

    let mut written = vec![false; managed.len()];
    let mut out = String::with_capacity(raw.len() + 256);
    let mut skipping_continuation = false;
    for line in raw.lines() {
        if skipping_continuation {
            skipping_continuation = ends_with_unescaped_backslash(line);
            continue;
        }
        if let Some(key) = parse_java_properties_key(line)
            && let Some(idx) = managed.iter().position(|(k, _)| *k == key)
        {
            if !written[idx] {
                out.push_str(managed[idx].0);
                out.push('=');
                out.push_str(&managed[idx].1);
                out.push('\n');
                written[idx] = true;
            }
            skipping_continuation = ends_with_unescaped_backslash(line);
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    for (idx, (k, v)) in managed.iter().enumerate() {
        if !written[idx] {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
    }
    out
}

fn escape_java_properties_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut leading = true;
    for ch in raw.chars() {
        match ch {
            '\\' => {
                leading = false;
                out.push_str("\\\\");
            }
            '\n' => {
                leading = false;
                out.push_str("\\n");
            }
            '\r' => {
                leading = false;
                out.push_str("\\r");
            }
            '\t' => {
                leading = false;
                out.push_str("\\t");
            }
            '\u{000C}' => {
                leading = false;
                out.push_str("\\f");
            }
            ' ' if leading => {
                out.push_str("\\ ");
            }
            '=' => {
                leading = false;
                out.push_str("\\=");
            }
            ':' => {
                leading = false;
                out.push_str("\\:");
            }
            other => {
                leading = false;
                out.push(other);
            }
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_config_files_emits_exact_upstream_toml_schema_and_properties() {
        let dir = std::env::temp_dir().join(format!("sunrise-srv-cfg-{}", Uuid::new_v4()));
        let mut srv = ManagedServer::new("Test Server", EngineId::new("horizon"), &dir);
        srv.settings.motd = "Line \"1\"\\path\nLine=2:ok".into();
        srv.settings.pvp = false;
        srv.settings.view_distance = 16;
        srv.settings.simulation_distance = 8;
        srv.settings.game_mode = "Creative".into();
        srv.settings.difficulty = "Hard".into();
        srv.settings.friends_only = true;
        srv.whitelist = vec![];

        let bin = Path::new("/opt/horizon/horizon-client");
        let res = Path::new("/opt/horizon/resources");
        srv.write_config_files_with_engine(Some(bin), Some(res)).unwrap();

        let toml_raw = std::fs::read_to_string(srv.server_dir.join("server.toml")).unwrap();
        let doc: toml::Table = toml_raw.parse().unwrap();

        let server_tbl = doc["server"].as_table().unwrap();
        let mut server_keys: Vec<&str> = server_tbl.keys().map(String::as_str).collect();
        server_keys.sort();
        assert_eq!(
            server_keys,
            vec![
                "max_players",
                "motd",
                "online_mode",
                "port",
                "simulation_distance",
                "view_distance",
                "whitelist",
            ]
        );
        assert_eq!(server_tbl["motd"].as_str(), Some(srv.settings.motd.as_str()));
        assert_eq!(server_tbl["view_distance"].as_integer(), Some(16));
        assert_eq!(server_tbl["simulation_distance"].as_integer(), Some(8));
        assert_eq!(server_tbl["whitelist"].as_bool(), Some(false));
        assert!(!server_tbl.contains_key("pvp"));

        let world_tbl = doc["world"].as_table().unwrap();
        let mut world_keys: Vec<&str> = world_tbl.keys().map(String::as_str).collect();
        world_keys.sort();
        assert_eq!(world_keys, vec!["difficulty", "game_mode"]);
        assert_eq!(world_tbl["game_mode"].as_str(), Some("creative"));
        assert_eq!(world_tbl["difficulty"].as_str(), Some("hard"));

        let props_tbl = doc["properties"].as_table().unwrap();
        assert_eq!(props_tbl["pvp"].as_bool(), Some(false));

        let engine_tbl = doc["engine"].as_table().unwrap();
        assert_eq!(engine_tbl["path"].as_str(), Some("/opt/horizon/horizon-client"));
        assert_eq!(engine_tbl["resources"].as_str(), Some("/opt/horizon/resources"));

        let props_raw = std::fs::read_to_string(srv.server_dir.join("server.properties")).unwrap();
        assert!(props_raw.contains("server-port=25565\n"));
        assert!(props_raw.contains("pvp=false\n"));
        assert!(props_raw.contains("white-list=false\n"));
        assert!(props_raw.contains("Line \"1\"\\\\path\\nLine\\=2\\:ok"));

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn write_config_files_preserves_unmanaged_properties_and_escapes_leading_ws() {
        let dir = std::env::temp_dir().join(format!("sunrise-srv-preserve-{}", Uuid::new_v4()));
        let mut srv = ManagedServer::new("Preserve Test", EngineId::new("horizon"), &dir);
        std::fs::create_dir_all(&srv.server_dir).unwrap();
        std::fs::write(
            srv.server_dir.join("server.properties"),
            "# User comment\nlevel-name=custom-world\nlevel-seed=12345\nmotd=Old\n",
        )
        .unwrap();
        srv.settings.motd = "  \u{000C}Hello".into();
        srv.write_config_files_with_engine(None, None).unwrap();

        let props = std::fs::read_to_string(srv.server_dir.join("server.properties")).unwrap();
        assert!(props.contains("# User comment\n"));
        assert!(props.contains("level-name=custom-world\n"));
        assert!(props.contains("level-seed=12345\n"));
        assert!(props.contains("motd=\\ \\ \\fHello\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_java_properties_replaces_multiline_managed_values() {
        let dir = std::env::temp_dir().join(format!("sunrise-srv-multiline-{}", Uuid::new_v4()));
        let mut srv = ManagedServer::new("Multiline Test", EngineId::new("horizon"), &dir);
        std::fs::create_dir_all(&srv.server_dir).unwrap();
        std::fs::write(
            srv.server_dir.join("server.properties"),
            "level-name=world\nmotd=Line 1 \\\n  Line 2 \\\n  Line 3\nlevel-seed=42\n",
        )
        .unwrap();
        srv.settings.motd = "\t  Next".into();
        srv.write_config_files_with_engine(None, None).unwrap();

        let props = std::fs::read_to_string(srv.server_dir.join("server.properties")).unwrap();
        assert!(props.contains("level-name=world\n"));
        assert!(props.contains("level-seed=42\n"));
        assert!(props.contains("motd=\\t  Next\n"));
        assert!(!props.contains("Line 2"));
        assert!(!props.contains("Line 3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

}
