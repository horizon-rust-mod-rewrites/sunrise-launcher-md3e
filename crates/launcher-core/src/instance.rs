//! Isolated game instances, launch options, Linux wrappers, and export/import.

use crate::builds::BuildChannel;
use crate::engine::EngineId;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LinuxLaunchTools {
    pub gamemode: bool,
    pub mangohud: bool,
    pub dedicated_gpu: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LaunchOptions {
    pub pre_launch_command: Option<String>,
    pub wrapper_command: Option<String>,
    pub env_vars: HashMap<String, String>,
    pub linux_tools: LinuxLaunchTools,
    pub sunrise_extras: bool,
}

impl LaunchOptions {
    /// Applies Linux environment variables (dedicated GPU) and wrapper prefixes (GameMode, MangoHud).
    pub fn resolved_env_and_wrapper(&self) -> (HashMap<String, String>, Option<String>) {
        let mut env = self.env_vars.clone();
        if self.linux_tools.dedicated_gpu {
            env.entry("DRI_PRIME".into()).or_insert_with(|| "1".into());
            env.entry("__NV_PRIME_RENDER_OFFLOAD".into())
                .or_insert_with(|| "1".into());
            env.entry("__GLX_VENDOR_LIBRARY_NAME".into())
                .or_insert_with(|| "nvidia".into());
        }

        let mut parts: Vec<String> = Vec::new();
        if self.linux_tools.gamemode {
            parts.push("gamemoderun".into());
        }
        if self.linux_tools.mangohud {
            parts.push("mangohud".into());
        }
        if let Some(custom) = &self.wrapper_command {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        let wrapper = if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        };
        (env, wrapper)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub group: String,
    pub engine: EngineId,
    pub channel: BuildChannel,
    /// When `None`, follows the channel's latest release automatically.
    pub pinned_version: Option<String>,
    pub icon_color_hex: String,
    pub icon_symbol: String,
    pub game_dir: PathBuf,
    pub play_time_secs: u64,
    pub last_played: Option<DateTime<Utc>>,
    pub launch_options: LaunchOptions,
}

impl Instance {
    pub fn new(
        name: impl Into<String>,
        group: impl Into<String>,
        engine: EngineId,
        data_root: &Path,
    ) -> Self {
        let name = name.into();
        let slug = sanitize_slug(&name);
        let id = format!("{}-{}", engine.as_str(), &Uuid::new_v4().to_string()[..8]);
        let game_dir = data_root
            .join("instances")
            .join(engine.as_str())
            .join(format!("{slug}-{}", &id[id.len().saturating_sub(4)..]));

        let (icon_color_hex, icon_symbol) = match engine.as_str() {
            "horizon" => ("#3F51B5".to_string(), "rocket_launch".to_string()),
            _ => ("#E65100".to_string(), "wb_sunny".to_string()),
        };

        Self {
            id,
            name,
            group: group.into(),
            engine,
            channel: BuildChannel::Stable,
            pinned_version: None,
            icon_color_hex,
            icon_symbol,
            game_dir,
            play_time_secs: 0,
            last_played: None,
            launch_options: LaunchOptions {
                sunrise_extras: true,
                ..Default::default()
            },
        }
    }

    pub fn formatted_play_time(&self) -> String {
        let mins = self.play_time_secs / 60;
        let hrs = mins / 60;
        let rem_mins = mins % 60;
        if hrs > 0 {
            format!("{hrs}h {rem_mins}m")
        } else if rem_mins > 0 {
            format!("{rem_mins}m")
        } else {
            "Never played".into()
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstanceStore {
    pub selected_instance_id: Option<String>,
    pub instances: Vec<Instance>,
}

impl InstanceStore {
    pub fn load(path: &Path, data_root: &Path) -> Result<Self> {
        if !path.exists() {
            let sunrise_default = Instance::new(
                "Sunrise Survival",
                "Default",
                EngineId::new("sunrise"),
                data_root,
            );
            let horizon_default = Instance::new(
                "Horizon Rust Dev",
                "Horizon",
                EngineId::new("horizon"),
                data_root,
            );
            return Ok(Self {
                selected_instance_id: Some(sunrise_default.id.clone()),
                instances: vec![sunrise_default, horizon_default],
            });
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

    pub fn selected(&self) -> Option<&Instance> {
        self.selected_instance_id
            .as_deref()
            .and_then(|id| self.instances.iter().find(|i| i.id == id))
            .or_else(|| self.instances.first())
    }

    pub fn selected_mut(&mut self) -> Option<&mut Instance> {
        let id = self.selected_instance_id.clone();
        if let Some(id) = id {
            if let Some(pos) = self.instances.iter().position(|i| i.id == id) {
                return self.instances.get_mut(pos);
            }
        }
        self.instances.first_mut()
    }

    /// Exports an instance to a clean `.zip` archive, excluding logs, caches, screenshots,
    /// backups, and world `playerdata/` / `stats/` / `advancements/`.
    pub fn export_instance(&self, instance_id: &str, out_zip: &Path) -> Result<usize> {
        let instance = self
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;

        let file = std::fs::File::create(out_zip)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // Write instance metadata manifest
        zip.start_file("instance.json", options)?;
        zip.write_all(serde_json::to_string_pretty(instance)?.as_bytes())?;
        let mut exported_files = 1usize;

        let allowed_top = [
            "options.txt",
            "servers.dat",
            "config",
            "resourcepacks",
            "shaderpacks",
            "sunrise-mods",
            "horizon-mods",
            "saves",
        ];

        if instance.game_dir.exists() {
            for entry_name in allowed_top {
                let candidate = instance.game_dir.join(entry_name);
                if candidate.is_file() {
                    zip.start_file(entry_name, options)?;
                    zip.write_all(&std::fs::read(&candidate)?)?;
                    exported_files += 1;
                } else if candidate.is_dir() {
                    exported_files +=
                        zip_dir_filtered(&mut zip, &instance.game_dir, &candidate, options)?;
                }
            }
        }

        zip.finish()?;
        Ok(exported_files)
    }
}

fn zip_dir_filtered<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    base: &Path,
    dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> Result<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "playerdata" | "stats" | "advancements" | "logs" | "screenshots" | "backups" | "cache"
        ) {
            continue;
        }
        if path.is_dir() {
            count += zip_dir_filtered(zip, base, &path, options)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            zip.start_file(rel, options)?;
            zip.write_all(&std::fs::read(&path)?)?;
            count += 1;
        }
    }
    Ok(count)
}

fn sanitize_slug(input: &str) -> String {
    let slug: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "instance".into()
    } else {
        trimmed.into()
    }
}
