//! High-level decoupled facade used by both the GPUI MD3E UI and the CLI.

use crate::builds::{BuildCatalog, GameBuild};
use crate::console::{LogBuffer, LogLevel};
use crate::engine::{EngineId, EngineRegistry, LaunchCommand};
use crate::instance::{Instance, InstanceStore};
use crate::mods::{ModEntry, ModKind, ModProvider, scan_installed};
use crate::profile::{LocalProfile, ProfileStore};
use crate::servers::{ManagedServer, ServerStore};
use crate::settings::LauncherSettings;
use crate::storage::{DataLocation, StorageReport};
use crate::worlds::{WorldSummary, list_worlds};
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;

pub struct LauncherService {
    pub location: DataLocation,
    pub engines: EngineRegistry,
    pub mod_providers: Vec<Arc<dyn ModProvider>>,
    pub settings: LauncherSettings,
    pub profiles: ProfileStore,
    pub instances: InstanceStore,
    pub builds: BuildCatalog,
    pub servers: ServerStore,
    pub console: LogBuffer,
}

impl LauncherService {
    pub fn open(engines: EngineRegistry, mod_providers: Vec<Arc<dyn ModProvider>>) -> Result<Self> {
        let location = DataLocation::resolve();
        std::fs::create_dir_all(&location.root_dir)?;

        let settings = LauncherSettings::load(&location.root_dir.join("settings.json"))?;
        let profiles = ProfileStore::load(&location.root_dir.join("profiles.json"))?;
        let instances = InstanceStore::load(&location.root_dir.join("instances.json"), &location.root_dir)?;
        let servers = ServerStore::load(&location.root_dir.join("servers.json"))?;

        let mut builds = BuildCatalog::default();
        for adapter in engines.list() {
            builds.builds.extend(adapter.default_builds());
        }

        let mut console = LogBuffer::new();
        console.push(
            LogLevel::Info,
            "launcher",
            format!(
                "Initialized Sunrise Launcher MD3E with {} engine(s) — offline local profiles active (Microsoft login disabled).",
                engines.list().len()
            ),
        );

        Ok(Self {
            location,
            engines,
            mod_providers,
            settings,
            profiles,
            instances,
            builds,
            servers,
            console,
        })
    }

    pub fn save_all(&self) -> Result<()> {
        self.settings.save(&self.location.root_dir.join("settings.json"))?;
        self.profiles.save(&self.location.root_dir.join("profiles.json"))?;
        self.instances.save(&self.location.root_dir.join("instances.json"))?;
        self.servers.save(&self.location.root_dir.join("servers.json"))?;
        Ok(())
    }

    pub fn active_profile(&self) -> Option<&LocalProfile> {
        self.profiles.active()
    }

    pub fn selected_instance(&self) -> Option<&Instance> {
        self.instances.selected()
    }

    pub fn resolve_build_for_instance(&self, instance: &Instance) -> Option<GameBuild> {
        if let Some(pinned) = &instance.pinned_version {
            if let Some(found) = self
                .builds
                .builds
                .iter()
                .find(|b| b.engine == instance.engine && &b.version == pinned)
            {
                return Some(found.clone());
            }
        }
        self.builds
            .latest_for(&instance.engine, instance.channel)
            .cloned()
    }

    pub fn prepare_launch_command(
        &mut self,
        instance_id: &str,
        world: Option<&str>,
    ) -> Result<LaunchCommand> {
        let instance = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;
        let adapter = self
            .engines
            .get(&instance.engine)
            .ok_or_else(|| anyhow::anyhow!("Engine adapter not registered: {}", instance.engine))?;
        let build = self
            .resolve_build_for_instance(&instance)
            .ok_or_else(|| anyhow::anyhow!("No build available for engine {}", instance.engine))?;
        let profile = self
            .profiles
            .active()
            .cloned()
            .unwrap_or_else(|| LocalProfile::new("Player"));

        let cmd = adapter.build_client_command(
            &instance,
            &build,
            &profile,
            &instance.launch_options,
            world,
        )?;
        self.console.push(
            LogLevel::Info,
            instance.engine.as_str(),
            format!(
                "Prepared launch for '{}' ({}) as offline player '{}' ({})",
                instance.name, build.version, profile.username, profile.offline_uuid
            ),
        );
        Ok(cmd)
    }

    pub fn discover_mods(&self, query: &str, kind: ModKind, engine: &EngineId) -> Vec<ModEntry> {
        let mut results = Vec::new();
        for provider in &self.mod_providers {
            if provider.supported_kinds().contains(&kind) {
                if let Ok(items) = provider.search(query, kind, engine) {
                    results.extend(items);
                }
            }
        }
        results
    }

    pub fn installed_mods(&self, instance: &Instance, kind: ModKind) -> Vec<ModEntry> {
        scan_installed(&instance.game_dir, &instance.engine, kind)
    }

    pub fn worlds_for_selected(&self) -> Vec<WorldSummary> {
        self.selected_instance()
            .map(|inst| list_worlds(&inst.game_dir))
            .unwrap_or_default()
    }

    pub fn create_server(&mut self, name: impl Into<String>, engine: EngineId) -> Result<ManagedServer> {
        let srv = ManagedServer::new(name, engine, &self.location.root_dir);
        std::fs::create_dir_all(&srv.server_dir)?;
        self.servers.servers.push(srv.clone());
        self.save_all()?;
        Ok(srv)
    }

    pub fn storage_report(&self) -> StorageReport {
        StorageReport::scan(&self.location.root_dir)
    }

    pub fn data_root(&self) -> PathBuf {
        self.location.root_dir.clone()
    }
}
