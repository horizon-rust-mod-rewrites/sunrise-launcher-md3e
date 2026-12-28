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
        let nvidia = cfg!(target_os = "linux")
            && std::path::Path::new("/proc/driver/nvidia/gpus").is_dir();
        self.resolved_env_and_wrapper_for_gpu(nvidia)
    }

    /// Applies Linux environment variables (dedicated GPU) using an explicit NVIDIA driver flag,
    /// avoiding NVIDIA GLX overrides on AMD/Intel Mesa systems.
    pub fn resolved_env_and_wrapper_for_gpu(
        &self,
        nvidia_driver_present: bool,
    ) -> (HashMap<String, String>, Option<String>) {
        let mut env = self.env_vars.clone();
        if self.linux_tools.dedicated_gpu {
            if nvidia_driver_present {
                env.entry("__NV_PRIME_RENDER_OFFLOAD".into())
                    .or_insert_with(|| "1".into());
                env.entry("__VK_LAYER_NV_optimus".into())
                    .or_insert_with(|| "NVIDIA_only".into());
                env.entry("__GLX_VENDOR_LIBRARY_NAME".into())
                    .or_insert_with(|| "nvidia".into());
            } else {
                env.entry("DRI_PRIME".into()).or_insert_with(|| "1".into());
            }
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

        let sunrise_extras = engine.as_str() == "sunrise";
        let channel = if engine.as_str() == "horizon" {
            BuildChannel::Nightly
        } else {
            BuildChannel::Stable
        };

        Self {
            id,
            name,
            group: group.into(),
            engine,
            channel,
            pinned_version: None,
            icon_color_hex,
            icon_symbol,
            game_dir,
            play_time_secs: 0,
            last_played: None,
            launch_options: LaunchOptions {
                sunrise_extras,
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
        if let Some(id) = id
            && let Some(pos) = self.instances.iter().position(|i| i.id == id)
        {
            return self.instances.get_mut(pos);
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
            "sunrise-native-mods",
            "sunrise-mods.txt",
            "horizon-mods",
            "horizon-native-mods",
            "horizon-mods.txt",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_linux_launch_tools_and_gpu_env() {
        let opts = LaunchOptions {
            pre_launch_command: None,
            wrapper_command: Some("nice -n 5".into()),
            env_vars: HashMap::new(),
            linux_tools: LinuxLaunchTools {
                gamemode: true,
                mangohud: true,
                dedicated_gpu: true,
            },
            sunrise_extras: true,
        };
        let (env, wrapper) = opts.resolved_env_and_wrapper_for_gpu(false);
        assert_eq!(env.get("DRI_PRIME").map(String::as_str), Some("1"));
        assert_eq!(wrapper.as_deref(), Some("gamemoderun mangohud nice -n 5"));
    }

    #[test]
    fn export_instance_strips_logs_and_playerdata() {
        let root = std::env::temp_dir().join(format!("sunrise-inst-test-{}", uuid::Uuid::new_v4()));
        let inst = Instance::new("My World", "Default", EngineId::new("sunrise"), &root);
        std::fs::create_dir_all(inst.game_dir.join("logs")).unwrap();
        std::fs::create_dir_all(inst.game_dir.join("saves/w1/playerdata")).unwrap();
        std::fs::write(inst.game_dir.join("options.txt"), "fov:90").unwrap();
        std::fs::write(inst.game_dir.join("logs/latest.log"), "secret").unwrap();
        std::fs::write(inst.game_dir.join("saves/w1/level.dat"), "world").unwrap();
        std::fs::write(inst.game_dir.join("saves/w1/playerdata/p.dat"), "uuid").unwrap();

        let store = InstanceStore {
            selected_instance_id: Some(inst.id.clone()),
            instances: vec![inst.clone()],
        };
        let out_zip = root.join("export.zip");
        let count = store.export_instance(&inst.id, &out_zip).unwrap();
        assert!(count >= 2);

        let f = std::fs::File::open(&out_zip).unwrap();
        let mut archive = zip::ZipArchive::new(f).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(names.contains(&"instance.json".to_string()));
        assert!(names.contains(&"options.txt".to_string()));
        assert!(names.contains(&"saves/w1/level.dat".to_string()));
        assert!(!names.iter().any(|n| n.contains("latest.log")));
        assert!(!names.iter().any(|n| n.contains("playerdata")));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_channel_matches_engine() {
        let root = std::env::temp_dir().join(format!("sunrise-chan-test-{}", uuid::Uuid::new_v4()));
        let hz = Instance::new("HZ", "Horizon", EngineId::new("horizon"), &root);
        let sr = Instance::new("SR", "Sunrise", EngineId::new("sunrise"), &root);
        assert_eq!(hz.channel, BuildChannel::Nightly);
        assert_eq!(sr.channel, BuildChannel::Stable);
    }

    #[test]
    fn gpu_env_respects_nvidia_driver_presence() {
        let opts = LaunchOptions {
            pre_launch_command: None,
            wrapper_command: None,
            env_vars: HashMap::new(),
            linux_tools: LinuxLaunchTools {
                gamemode: false,
                mangohud: false,
                dedicated_gpu: true,
            },
            sunrise_extras: false,
        };
        let (amd_env, _) = opts.resolved_env_and_wrapper_for_gpu(false);
        assert_eq!(amd_env.get("DRI_PRIME").map(String::as_str), Some("1"));
        assert!(!amd_env.contains_key("__NV_PRIME_RENDER_OFFLOAD"));
        assert!(!amd_env.contains_key("__VK_LAYER_NV_optimus"));
        assert!(!amd_env.contains_key("__GLX_VENDOR_LIBRARY_NAME"));

        let (nv_env, _) = opts.resolved_env_and_wrapper_for_gpu(true);
        assert_eq!(nv_env.get("__NV_PRIME_RENDER_OFFLOAD").map(String::as_str), Some("1"));
        assert_eq!(
            nv_env.get("__VK_LAYER_NV_optimus").map(String::as_str),
            Some("NVIDIA_only")
        );
        assert_eq!(
            nv_env.get("__GLX_VENDOR_LIBRARY_NAME").map(String::as_str),
            Some("nvidia")
        );
        assert!(!nv_env.contains_key("DRI_PRIME"));
    }
}
