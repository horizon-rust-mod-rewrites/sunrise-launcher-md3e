//! Concrete [`EngineAdapter`] and [`ModProvider`] for **Horizon Rust**.

use anyhow::Result;
use launcher_core::builds::{BuildChannel, GameBuild};
use launcher_core::engine::{EngineAdapter, EngineCapabilities, EngineId, LaunchCommand, PreparePlan};
use launcher_core::instance::{Instance, LaunchOptions};
use launcher_core::mods::{ModEntry, ModKind, ModProvider};
use launcher_core::profile::LocalProfile;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const HORIZON_ENGINE_ID: &str = "horizon";

pub struct HorizonEngine;

impl HorizonEngine {
    pub fn new() -> Self {
        Self
    }
}

impl Default for HorizonEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineAdapter for HorizonEngine {
    fn id(&self) -> EngineId {
        EngineId::new(HORIZON_ENGINE_ID)
    }

    fn display_name(&self) -> &str {
        "Horizon Rust"
    }

    fn description(&self) -> &str {
        "Upstream Horizon Minecraft engine in Rust with native Rust mod rewrites and offline-first launch."
    }

    fn repository_url(&self) -> &str {
        "https://gitlab.com/horizon-rust/horizon"
    }

    fn default_data_subdir(&self) -> &str {
        "horizon"
    }

    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            supports_native_rust_mods: true,
            supports_content_mods: true,
            supports_resource_packs: true,
            supports_shader_packs: true,
            supports_data_packs: true,
            supports_dedicated_server: true,
            supports_extras_toggle: false,
            mod_file_extension: "hmod".into(),
        }
    }

    fn available_channels(&self) -> Vec<BuildChannel> {
        vec![BuildChannel::Stable, BuildChannel::Nightly, BuildChannel::Dev]
    }

    fn default_builds(&self) -> Vec<GameBuild> {
        vec![
            GameBuild {
                id: "horizon:0.1.0-dev".into(),
                engine: self.id(),
                version: "0.1.0-dev".into(),
                channel: BuildChannel::Dev,
                installed: false,
                prepared: false,
                extras_enabled: false,
                binary_path: None,
                resources_dir: None,
                download_url: Some("https://gitlab.com/horizon-rust/horizon".into()),
                sha256: None,
                commit: None,
                published_at: None,
            },
            GameBuild {
                id: "horizon:nightly".into(),
                engine: self.id(),
                version: "nightly".into(),
                channel: BuildChannel::Nightly,
                installed: false,
                prepared: false,
                extras_enabled: false,
                binary_path: None,
                resources_dir: None,
                download_url: Some("https://gitlab.com/horizon-rust/horizon".into()),
                sha256: None,
                commit: None,
                published_at: None,
            },
        ]
    }

    fn plan_prepare(
        &self,
        build: &GameBuild,
        minecraft_dir: Option<&Path>,
        data_root: &Path,
    ) -> PreparePlan {
        let target_assets_dir = data_root.join("prepared").join("horizon").join(&build.version);
        PreparePlan {
            engine: self.id(),
            build_version: build.version.clone(),
            source_minecraft_dir: minecraft_dir.map(Path::to_path_buf),
            target_assets_dir,
            steps: vec![
                format!("Verify SHA-256 checksums for Horizon Rust build {}", build.version),
                "Prepare vanilla assets & sounds into Horizon asset cache (offline)".into(),
            ],
        }
    }

    fn build_client_command(
        &self,
        instance: &Instance,
        build: &GameBuild,
        profile: &LocalProfile,
        options: &LaunchOptions,
        world_to_join: Option<&str>,
    ) -> Result<LaunchCommand> {
        let program = build
            .binary_path
            .clone()
            .unwrap_or_else(|| PathBuf::from(exe_name("horizon-client")));

        let mut args = Vec::new();
        let resolved_resources = build
            .resources_dir
            .as_ref()
            .filter(|p| p.is_dir())
            .cloned()
            .or_else(|| {
                program
                    .parent()
                    .map(|p| p.join("resources"))
                    .filter(|p| p.is_dir())
            })
            .or_else(|| {
                program
                    .parent()
                    .map(|p| p.join(".local").join("horizon-client").join("26.3"))
                    .filter(|p| p.is_dir())
            });
        if let Some(resources_dir) = resolved_resources {
            args.push("--resources".into());
            args.push(resources_dir.to_string_lossy().to_string());
        }

        let game_dir_str = instance.game_dir.to_string_lossy().to_string();
        args.extend([
            "--game-dir".into(),
            game_dir_str.clone(),
            "--home".into(),
            game_dir_str.clone(),
            "--name".into(),
            profile.username.clone(),
        ]);

        if let Some(world) = world_to_join {
            args.push("--quickPlaySingleplayer".into());
            args.push(world.to_string());
        }

        let (mut env, wrapper_command) = options.resolved_env_and_wrapper();
        env.entry("HORIZON_HOME".into())
            .or_insert(game_dir_str);
        env.entry("HORIZON_PLAYER_NAME".into())
            .or_insert_with(|| profile.username.clone());

        Ok(LaunchCommand {
            program,
            args,
            env,
            working_dir: instance.game_dir.clone(),
            pre_launch_command: options.pre_launch_command.clone(),
            wrapper_command,
        })
    }

    fn build_server_command(
        &self,
        server_dir: &Path,
        build: &GameBuild,
        _port: u16,
    ) -> Result<LaunchCommand> {
        let server_exe = exe_name("horizon-server");
        let program = build
            .binary_path
            .as_ref()
            .and_then(|p| p.parent().map(|dir| dir.join(&server_exe)))
            .unwrap_or_else(|| PathBuf::from(server_exe));

        let server_dir_str = server_dir.to_string_lossy().to_string();
        let mut env = HashMap::new();
        env.insert("HORIZON_HOME".into(), server_dir_str.clone());

        Ok(LaunchCommand {
            program,
            args: vec![
                "--dir".into(),
                server_dir_str,
                "run".into(),
            ],
            env,
            working_dir: server_dir.to_path_buf(),
            pre_launch_command: None,
            wrapper_command: None,
        })
    }
}

fn exe_name(base: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Mod provider for `horizon-rust-mod-rewrites` native Rust mods.
pub struct HorizonModProvider;

impl ModProvider for HorizonModProvider {
    fn provider_id(&self) -> &str {
        "horizon-rust-mods"
    }

    fn display_name(&self) -> &str {
        "Horizon Rust Mod Rewrites"
    }

    fn supported_kinds(&self) -> Vec<ModKind> {
        vec![ModKind::NativeMod, ModKind::ContentMod]
    }

    fn curated_catalog(&self) -> Vec<ModEntry> {
        vec![
            ModEntry {
                id: "horizon-sodium-rs".into(),
                name: "Horizon Render Boost (Rust)".into(),
                summary: "Chunk meshing and renderer optimization rewrite for Horizon Rust.".into(),
                version: "0.1.0".into(),
                author: "horizon-rust-mod-rewrites".into(),
                kind: ModKind::NativeMod,
                source: "Horizon Rust Rewrites".into(),
                compatible_engines: vec![EngineId::new(HORIZON_ENGINE_ID)],
                enabled: false,
                installed_path: None,
                download_url: Some("https://github.com/horizon-rust-mod-rewrites".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
            ModEntry {
                id: "horizon-minimap-rs".into(),
                name: "Horizon Minimap (Rust)".into(),
                summary: "Native Rust minimap and waypoint mod rewritten for Horizon.".into(),
                version: "0.1.0".into(),
                author: "horizon-rust-mod-rewrites".into(),
                kind: ModKind::NativeMod,
                source: "Horizon Rust Rewrites".into(),
                compatible_engines: vec![EngineId::new(HORIZON_ENGINE_ID)],
                enabled: false,
                installed_path: None,
                download_url: Some("https://github.com/horizon-rust-mod-rewrites".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
        ]
    }

    fn search(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>> {
        if engine.as_str() != HORIZON_ENGINE_ID
            || !matches!(kind, ModKind::NativeMod | ModKind::ContentMod)
        {
            return Ok(Vec::new());
        }
        let q = query.trim().to_ascii_lowercase();
        let mut merged = self.curated_catalog();
        if let Ok(live) = launcher_core::net::fetch_horizon_mod_registry(engine)
            && !live.is_empty()
        {
            let mut seen: std::collections::HashSet<String> =
                live.iter().map(|m| m.id.clone()).collect();
            let mut combined = live;
            for item in merged {
                if seen.insert(item.id.clone()) {
                    combined.push(item);
                }
            }
            merged = combined;
        }

        Ok(merged
            .into_iter()
            .filter(|m| m.kind == kind)
            .filter(|m| {
                q.is_empty()
                    || m.name.to_ascii_lowercase().contains(&q)
                    || m.summary.to_ascii_lowercase().contains(&q)
                    || m.id.to_ascii_lowercase().contains(&q)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_offline_horizon_command_without_microsoft_flags() {
        let engine = HorizonEngine::new();
        let build = &engine.default_builds()[0];
        let inst = Instance::new("Horizon Test", "Horizon", engine.id(), Path::new("/tmp/h"));
        let profile = LocalProfile::new("Capy");
        let cmd = engine
            .build_client_command(&inst, build, &profile, &inst.launch_options, Some("MyWorld"))
            .unwrap();
        assert!(cmd.args.contains(&"--game-dir".to_string()));
        assert!(cmd.args.contains(&"--home".to_string()));
        assert!(cmd.args.contains(&"--name".to_string()));
        assert!(cmd.args.contains(&"Capy".to_string()));
        assert!(cmd.args.contains(&"--quickPlaySingleplayer".to_string()));
        assert!(cmd.args.contains(&"MyWorld".to_string()));
        assert_eq!(cmd.env.get("HORIZON_PLAYER_NAME").map(String::as_str), Some("Capy"));
        assert!(cmd.env.contains_key("HORIZON_HOME"));
        for forbidden in [
            "--offline",
            "--player",
            "--uuid",
            "--world",
            "--sunrise-extras",
            "--skin",
        ] {
            assert!(!cmd.args.contains(&forbidden.to_string()), "unexpected flag {forbidden}");
        }
        assert!(!cmd.args.iter().any(|a| a.contains("token")));
    }

    #[test]
    fn builds_valid_horizon_server_command() {
        let engine = HorizonEngine::new();
        let build = &engine.default_builds()[0];
        let cmd = engine
            .build_server_command(Path::new("/tmp/srv"), build, 25565)
            .unwrap();
        assert_eq!(cmd.args, vec!["--dir", "/tmp/srv", "run"]);
        assert_eq!(cmd.env.get("HORIZON_HOME").map(String::as_str), Some("/tmp/srv"));
    }
}
