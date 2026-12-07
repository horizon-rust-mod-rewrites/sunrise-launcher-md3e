//! High-level decoupled facade used by both the GPUI MD3E UI and the CLI.

use crate::builds::{BuildCatalog, GameBuild};
use crate::console::{LogBuffer, LogLevel};
use crate::engine::{EngineId, EngineRegistry, LaunchCommand};
use crate::instance::{Instance, InstanceStore};
use crate::mods::{ModEntry, ModKind, ModProvider, scan_installed};
use crate::net::{
    download_verified_file, extract_build_archive, fetch_github_releases, search_modrinth_packs,
    upload_scrubbed_log_to_mclogs,
};
use crate::process::RunningProcess;
use crate::profile::{LocalProfile, ProfileStore};
use crate::security::{open_safe_url_in_browser, verify_safe_url, verify_sha256};
use crate::servers::{ManagedServer, ServerStore};
use crate::settings::LauncherSettings;
use crate::storage::{DataLocation, StorageReport};
use crate::worlds::{WorldSummary, list_worlds};
use anyhow::Result;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct LauncherService {
    pub location: DataLocation,
    pub engines: EngineRegistry,
    pub mod_providers: Vec<Arc<dyn ModProvider>>,
    pub settings: LauncherSettings,
    pub profiles: ProfileStore,
    pub instances: InstanceStore,
    pub builds: BuildCatalog,
    pub servers: ServerStore,
    pub console: Arc<Mutex<LogBuffer>>,
    pub active_game: Option<RunningProcess>,
}

impl LauncherService {
    pub fn open(engines: EngineRegistry, mod_providers: Vec<Arc<dyn ModProvider>>) -> Result<Self> {
        let location = DataLocation::resolve();
        std::fs::create_dir_all(&location.root_dir)?;

        let settings = LauncherSettings::load(&location.root_dir.join("settings.json"))?;
        let profiles = ProfileStore::load(&location.root_dir.join("profiles.json"))?;
        let instances =
            InstanceStore::load(&location.root_dir.join("instances.json"), &location.root_dir)?;
        let servers = ServerStore::load(&location.root_dir.join("servers.json"))?;

        let builds_path = location.root_dir.join("builds.json");
        let mut builds = if builds_path.exists() {
            std::fs::read_to_string(&builds_path)
                .ok()
                .and_then(|s| serde_json::from_str::<BuildCatalog>(&s).ok())
                .unwrap_or_default()
        } else {
            BuildCatalog::default()
        };
        for adapter in engines.list() {
            builds.upsert_builds(adapter.default_builds());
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
            console: Arc::new(Mutex::new(console)),
            active_game: None,
        })
    }

    pub fn log(&self, level: LogLevel, source: impl Into<String>, message: impl Into<String>) {
        if let Ok(mut buf) = self.console.lock() {
            buf.push(level, source, message);
        }
    }

    pub fn save_all(&self) -> Result<()> {
        self.settings.save(&self.location.root_dir.join("settings.json"))?;
        self.profiles.save(&self.location.root_dir.join("profiles.json"))?;
        self.instances.save(&self.location.root_dir.join("instances.json"))?;
        self.servers.save(&self.location.root_dir.join("servers.json"))?;
        std::fs::write(self.location.root_dir.join("builds.json"), serde_json::to_string_pretty(&self.builds)?)?;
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

    /// Fetches live GitHub Releases for the selected engine over verified HTTPS.
    pub fn refresh_engine_releases(&mut self, engine_id: &EngineId) -> Result<usize> {
        let repo_url = self
            .engines
            .get(engine_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown engine: {engine_id}"))?
            .repository_url()
            .to_string();
        verify_safe_url(&repo_url)?;
        let owner_repo = repo_url
            .trim_start_matches("https://github.com/")
            .trim_end_matches('/');
        if !owner_repo.contains('/') {
            anyhow::bail!("Engine repository '{repo_url}' is an org URL without a specific repo");
        }
        let fetched = fetch_github_releases(owner_repo, engine_id)?;
        let count = fetched.len();
        self.builds.upsert_builds(fetched);
        self.log(
            LogLevel::Info,
            "releases",
            format!("Fetched {count} release(s) from https://github.com/{owner_repo}"),
        );
        Ok(count)
    }

    /// Downloads a build archive over verified HTTPS, enforces its SHA-256 hashsum,
    /// extracts it, and records the located client executable path.
    pub fn download_build_verified(&mut self, build_id: &str) -> Result<String> {
        let build = self
            .builds
            .builds
            .iter()
            .find(|b| b.id == build_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Build not found: {build_id}"))?;
        let url = build
            .download_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Build '{build_id}' has no verified download URL"))?;
        let filename = url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("release-asset.zip");
        let build_dir = self
            .location
            .root_dir
            .join("builds")
            .join(build.engine.as_str())
            .join(&build.version);
        let archive_path = build_dir.join(filename);

        let sha256 = download_verified_file(url, &archive_path, build.sha256.as_deref(), None)?;
        let bin_path = extract_build_archive(&archive_path, &build_dir.join("extracted"), &build.engine)?;
        if let Some(entry) = self.builds.builds.iter_mut().find(|b| b.id == build_id) {
            entry.installed = true;
            entry.binary_path = Some(bin_path.clone());
            entry.sha256 = Some(sha256.clone());
        }
        let _ = self.save_all();
        self.log(
            LogLevel::Info,
            "security",
            format!(
                "Downloaded, SHA-256 verified ({sha256}), and extracted build '{build_id}' -> {}",
                bin_path.display()
            ),
        );
        Ok(sha256)
    }

    /// Ensures the selected instance has a downloaded & extracted engine binary on disk.
    pub fn ensure_instance_build_installed(&mut self, instance_id: &str) -> Result<String> {
        let instance = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;

        if let Some(existing) = self.resolve_build_for_instance(&instance) {
            if let Some(bin) = &existing.binary_path {
                if bin.exists() {
                    return Ok(existing.id);
                }
            }
        }

        // Fetch live GitHub Releases so we have the real platform asset URL + SHA-256 digest
        let _ = self.refresh_engine_releases(&instance.engine);

        // Pick a release with a real downloadable archive (preferring instance channel, falling back to any available)
        let candidate = self
            .builds
            .builds
            .iter()
            .find(|b| {
                b.engine == instance.engine
                    && b.channel == instance.channel
                    && b.download_url.as_deref().is_some_and(|u| u.ends_with(".zip") || u.ends_with(".tar.gz"))
            })
            .or_else(|| {
                self.builds.builds.iter().find(|b| {
                    b.engine == instance.engine
                        && b.download_url.as_deref().is_some_and(|u| u.ends_with(".zip") || u.ends_with(".tar.gz"))
                })
            })
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No downloadable release archive found for engine '{}'. Import a local binary or check releases.",
                    instance.engine
                )
            })?;

        self.download_build_verified(&candidate.id)?;
        if let Some(inst_mut) = self.instances.instances.iter_mut().find(|i| i.id == instance_id) {
            inst_mut.pinned_version = Some(candidate.version.clone());
        }
        let _ = self.save_all();
        Ok(candidate.id)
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
        self.log(
            LogLevel::Info,
            instance.engine.as_str(),
            format!(
                "Prepared launch for '{}' ({}) as offline player '{}' ({})",
                instance.name, build.version, profile.username, profile.offline_uuid
            ),
        );
        Ok(cmd)
    }

    /// Ensures the engine binary is installed (downloading & verifying SHA-256 if needed),
    /// then spawns the game client process and streams its stdout/stderr into the Console buffer.
    pub fn launch_instance(&mut self, instance_id: &str, world: Option<&str>) -> Result<()> {
        let _ = self.ensure_instance_build_installed(instance_id)?;
        let cmd = self.prepare_launch_command(instance_id, world)?;
        let proc = RunningProcess::spawn(instance_id, &cmd, Arc::clone(&self.console))?;
        self.active_game = Some(proc);
        Ok(())
    }

    pub fn stop_active_game(&mut self) -> Result<()> {
        if let Some(mut proc) = self.active_game.take() {
            proc.stop()?;
            self.log(LogLevel::Info, "launcher", "Stopped running game process.");
        }
        Ok(())
    }

    /// Verifies a mod's local SHA-256 hashsum against its expected digest (or computes it).
    pub fn verify_mod_hash(&self, entry: &ModEntry) -> Result<String> {
        let Some(path) = &entry.installed_path else {
            if let Some(expected) = &entry.sha256 {
                return Ok(expected.clone());
            }
            anyhow::bail!("Mod '{}' is not installed locally yet", entry.name);
        };
        let hash = if let Some(expected) = &entry.sha256 {
            verify_sha256(path, expected)?
        } else {
            crate::security::sha256_file(path)?
        };
        self.log(
            LogLevel::Info,
            "security",
            format!("Verified hashsum for '{}': SHA-256 {hash}", entry.name),
        );
        Ok(hash)
    }

    /// Builds a verified VirusTotal link for a mod and opens it in the user's browser.
    pub fn open_mod_in_virustotal(&self, entry: &ModEntry) -> Result<String> {
        let vt_url = entry.virustotal_scan_url()?;
        let opened = open_safe_url_in_browser(&vt_url)?;
        self.log(
            LogLevel::Info,
            "security",
            format!("Opened VirusTotal scan link for '{}': {opened}", entry.name),
        );
        Ok(opened)
    }

    /// Scrubs private paths/usernames/player names and uploads the console log to mclo.gs.
    pub fn share_scrubbed_log(&self) -> Result<String> {
        let names: Vec<String> = self
            .profiles
            .profiles
            .iter()
            .map(|p| p.username.clone())
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let scrubbed = self
            .console
            .lock()
            .map_err(|_| anyhow::anyhow!("Console lock poisoned"))?
            .export_scrubbed(&refs);
        let url = upload_scrubbed_log_to_mclogs(&scrubbed)?;
        self.log(
            LogLevel::Info,
            "console",
            format!("Uploaded scrubbed log to verified URL: {url}"),
        );
        Ok(url)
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

    pub fn search_live_modrinth(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>> {
        search_modrinth_packs(query, kind, engine)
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
