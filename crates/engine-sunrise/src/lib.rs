//! Concrete [`EngineAdapter`] and [`ModProvider`] for **Sunrise** (`sunrise-org/sunrise`).

use anyhow::Result;
use launcher_core::builds::{BuildChannel, GameBuild};
use launcher_core::engine::{EngineAdapter, EngineCapabilities, EngineId, LaunchCommand, PreparePlan};
use launcher_core::instance::{Instance, LaunchOptions};
use launcher_core::mods::{ModEntry, ModKind, ModProvider};
use launcher_core::profile::LocalProfile;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const SUNRISE_ENGINE_ID: &str = "sunrise";

pub struct SunriseEngine;

impl SunriseEngine {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SunriseEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineAdapter for SunriseEngine {
    fn id(&self) -> EngineId {
        EngineId::new(SUNRISE_ENGINE_ID)
    }

    fn display_name(&self) -> &str {
        "Sunrise"
    }

    fn description(&self) -> &str {
        "Minecraft: Java Edition rewritten in Rust with .smod native/content mods and Sunrise Extras."
    }

    fn repository_url(&self) -> &str {
        "https://github.com/sunrise-org/sunrise"
    }

    fn default_data_subdir(&self) -> &str {
        "sunrise"
    }

    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            supports_native_rust_mods: true,
            supports_content_mods: true,
            supports_resource_packs: true,
            supports_shader_packs: true,
            supports_data_packs: true,
            supports_dedicated_server: true,
            supports_extras_toggle: true,
            mod_file_extension: "smod".into(),
        }
    }

    fn available_channels(&self) -> Vec<BuildChannel> {
        vec![BuildChannel::Stable, BuildChannel::Nightly, BuildChannel::Dev]
    }

    fn default_builds(&self) -> Vec<GameBuild> {
        vec![
            GameBuild {
                id: "sunrise:1.4.1".into(),
                engine: self.id(),
                version: "1.4.1".into(),
                channel: BuildChannel::Stable,
                installed: false,
                prepared: false,
                extras_enabled: true,
                binary_path: None,
                resources_dir: None,
                download_url: Some("https://github.com/sunrise-org/sunrise/releases".into()),
                sha256: None,
                commit: None,
                published_at: None,
            },
            GameBuild {
                id: "sunrise:nightly-latest".into(),
                engine: self.id(),
                version: "nightly-latest".into(),
                channel: BuildChannel::Nightly,
                installed: false,
                prepared: false,
                extras_enabled: true,
                binary_path: None,
                resources_dir: None,
                download_url: Some("https://github.com/sunrise-org/sunrise/releases".into()),
                sha256: None,
                commit: None,
                published_at: None,
            },
            GameBuild {
                id: "sunrise:dev-main".into(),
                engine: self.id(),
                version: "dev-main".into(),
                channel: BuildChannel::Dev,
                installed: false,
                prepared: false,
                extras_enabled: true,
                binary_path: None,
                resources_dir: None,
                download_url: Some("https://github.com/sunrise-org/sunrise/releases".into()),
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
        let target_assets_dir = data_root.join("prepared").join("sunrise").join(&build.version);
        let mut steps = vec![
            format!("Verify SHA-256 checksums for Sunrise build {}", build.version),
            "Run sunrise-prepare against local Minecraft assets & jars (offline, no Microsoft auth)".into(),
            "Copy sound assets via sunrise-prepare sounds".into(),
        ];
        if minecraft_dir.is_none() {
            steps.push("Prompt user for local Minecraft directory or cached asset bundle".into());
        }
        PreparePlan {
            engine: self.id(),
            build_version: build.version.clone(),
            source_minecraft_dir: minecraft_dir.map(Path::to_path_buf),
            target_assets_dir,
            steps,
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
            .unwrap_or_else(|| PathBuf::from(exe_name("sunrise-client")));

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
        env.entry("SUNRISE_HOME".into())
            .or_insert(game_dir_str);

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
        let server_exe = exe_name("sunrise-server");
        let program = build
            .binary_path
            .as_ref()
            .and_then(|p| p.parent().map(|dir| dir.join(&server_exe)))
            .unwrap_or_else(|| PathBuf::from(server_exe));

        let server_dir_str = server_dir.to_string_lossy().to_string();
        let mut env = HashMap::new();
        env.insert("SUNRISE_HOME".into(), server_dir_str.clone());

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

/// Curated Sunrise Registry + Modrinth Packs provider (verified HTTPS links only, no Java mods).
pub struct SunriseModProvider;

impl ModProvider for SunriseModProvider {
    fn provider_id(&self) -> &str {
        "sunrise-registry"
    }

    fn display_name(&self) -> &str {
        "Sunrise Registry & Packs"
    }

    fn supported_kinds(&self) -> Vec<ModKind> {
        vec![
            ModKind::NativeMod,
            ModKind::ContentMod,
            ModKind::ResourcePack,
            ModKind::ShaderPack,
            ModKind::DataPack,
        ]
    }

    fn curated_catalog(&self) -> Vec<ModEntry> {
        vec![
            ModEntry {
                id: "sunrise-extras-hud".into(),
                name: "Sunrise HUD Extras".into(),
                summary: "Lightweight native Rust HUD overlays, coordinates, and FPS telemetry.".into(),
                version: "0.4.2".into(),
                author: "sunrise-org".into(),
                kind: ModKind::NativeMod,
                source: "Sunrise Registry".into(),
                compatible_engines: vec![EngineId::new(SUNRISE_ENGINE_ID)],
                enabled: false,
                installed_path: None,
                download_url: Some("https://github.com/sunrise-org/sunrise-mods".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
            ModEntry {
                id: "sunrise-copper-tools".into(),
                name: "Copper Craftables (.smod)".into(),
                summary: "Data-driven .smod content pack adding copper tools and decorative blocks.".into(),
                version: "1.1.0".into(),
                author: "sunrise-community".into(),
                kind: ModKind::ContentMod,
                source: "Sunrise Registry".into(),
                compatible_engines: vec![EngineId::new(SUNRISE_ENGINE_ID)],
                enabled: false,
                installed_path: None,
                download_url: Some("https://github.com/sunrise-org/sunrise-mods".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
            ModEntry {
                id: "faithful-32x".into(),
                name: "Faithful 32x".into(),
                summary: "Classic 32x vanilla-faithful resource pack from Modrinth.".into(),
                version: "26.3".into(),
                author: "Faithful Team".into(),
                kind: ModKind::ResourcePack,
                source: "Modrinth".into(),
                compatible_engines: vec![
                    EngineId::new(SUNRISE_ENGINE_ID),
                    EngineId::new("horizon"),
                ],
                enabled: false,
                installed_path: None,
                download_url: Some("https://modrinth.com/resourcepack/faithful-32x".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
            ModEntry {
                id: "complementary-unbound".into(),
                name: "Complementary Shaders - Unbound".into(),
                summary: "Iris/OptiFine-compatible shader pack tuned for Sunrise & Horizon.".into(),
                version: "5.4".into(),
                author: "EminGT".into(),
                kind: ModKind::ShaderPack,
                source: "Modrinth".into(),
                compatible_engines: vec![
                    EngineId::new(SUNRISE_ENGINE_ID),
                    EngineId::new("horizon"),
                ],
                enabled: false,
                installed_path: None,
                download_url: Some("https://modrinth.com/shader/complementary-unbound".into()),
                icon_url: None,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            },
            ModEntry {
                id: "terralith".into(),
                name: "Terralith".into(),
                summary: "Overworld worldgen data pack adding 85+ biomes with vanilla blocks.".into(),
                version: "2.5.8".into(),
                author: "Stardust Labs".into(),
                kind: ModKind::DataPack,
                source: "Modrinth".into(),
                compatible_engines: vec![
                    EngineId::new(SUNRISE_ENGINE_ID),
                    EngineId::new("horizon"),
                ],
                enabled: false,
                installed_path: None,
                download_url: Some("https://modrinth.com/datapack/terralith".into()),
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
        let q = query.trim().to_ascii_lowercase();
        let mut merged = self.curated_catalog();
        if engine.as_str() == SUNRISE_ENGINE_ID
            && matches!(kind, ModKind::NativeMod | ModKind::ContentMod)
            && let Ok(live) = launcher_core::net::fetch_sunrise_mod_registry(engine)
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
            .filter(|m| m.kind == kind && m.compatible_engines.contains(engine))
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
    fn builds_offline_launch_command_without_microsoft_flags() {
        let engine = SunriseEngine::new();
        let build = &engine.default_builds()[0];
        let instance = Instance::new("Test", "Default", engine.id(), Path::new("/tmp/s"));
        let profile = LocalProfile::new("Capy");
        let cmd = engine
            .build_client_command(&instance, build, &profile, &instance.launch_options, Some("MyWorld"))
            .unwrap();
        assert!(cmd.args.contains(&"--game-dir".to_string()));
        assert!(cmd.args.contains(&"--home".to_string()));
        assert!(cmd.args.contains(&"--name".to_string()));
        assert!(cmd.args.contains(&"Capy".to_string()));
        assert!(cmd.args.contains(&"--quickPlaySingleplayer".to_string()));
        assert!(cmd.args.contains(&"MyWorld".to_string()));
        for forbidden in [
            "--offline",
            "--username",
            "--uuid",
            "--sunrise-extras",
            "--skin",
            "--quick-play-singleplayer",
        ] {
            assert!(!cmd.args.contains(&forbidden.to_string()), "unexpected flag {forbidden}");
        }
        assert!(!cmd.args.iter().any(|a| a.contains("token")));
    }

    #[test]
    fn builds_valid_sunrise_server_command() {
        let engine = SunriseEngine::new();
        let build = &engine.default_builds()[0];
        let cmd = engine
            .build_server_command(Path::new("/tmp/srv"), build, 25565)
            .unwrap();
        assert_eq!(cmd.args, vec!["--dir", "/tmp/srv", "run"]);
    }
}
