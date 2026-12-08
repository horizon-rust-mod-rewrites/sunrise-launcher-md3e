//! High-level decoupled facade used by both the GPUI MD3E UI and the CLI.

use crate::builds::{BuildCatalog, BuildChannel, GameBuild, is_real_archive_url};
use crate::console::{LogBuffer, LogLevel};
use crate::engine::{EngineId, EngineRegistry, LaunchCommand};
use crate::instance::{Instance, InstanceStore};
use crate::mods::{ModEntry, ModKind, ModProvider, scan_installed, scan_installed_metadata};
use crate::net::{
    download_verified_file, extract_build_archive, fetch_engine_releases, filename_from_url,
    sanitize_path_segment, search_modrinth_packs, upload_scrubbed_log_to_mclogs,
};
use crate::process::RunningProcess;
use crate::profile::{LocalProfile, ProfileStore};
use crate::security::{open_safe_url_in_browser, verify_safe_url, verify_sha256};
use crate::servers::{ManagedServer, ServerStatus, ServerStore};
use crate::settings::LauncherSettings;
use crate::storage::{DataLocation, StorageReport};
use crate::worlds::{WorldSummary, list_worlds};
use anyhow::Result;
use chrono::Utc;
use std::collections::HashMap;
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
    pub active_servers: HashMap<String, RunningProcess>,
}

impl LauncherService {
    pub fn open(engines: EngineRegistry, mod_providers: Vec<Arc<dyn ModProvider>>) -> Result<Self> {
        let location = DataLocation::resolve();
        std::fs::create_dir_all(&location.root_dir)?;

        let settings = LauncherSettings::load(&location.root_dir.join("settings.json"))?;
        let profiles = ProfileStore::load(&location.root_dir.join("profiles.json"))?;
        let instances =
            InstanceStore::load(&location.root_dir.join("instances.json"), &location.root_dir)?;
        let mut servers = ServerStore::load(&location.root_dir.join("servers.json"))?;
        for srv in &mut servers.servers {
            if matches!(srv.status, ServerStatus::Running | ServerStatus::Starting) {
                srv.status = ServerStatus::Stopped;
            }
        }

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
            active_servers: HashMap::new(),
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
        if let Some(pinned) = &instance.pinned_version
            && let Some(found) = self
                .builds
                .builds
                .iter()
                .find(|b| b.engine == instance.engine && &b.version == pinned)
        {
            return Some(found.clone());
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
        let fetched = fetch_engine_releases(&repo_url, engine_id)?;
        let count = fetched.len();
        self.builds.upsert_builds(fetched);
        self.log(
            LogLevel::Info,
            "releases",
            format!("Fetched {count} release(s) from {repo_url}"),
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
        let safe_version = sanitize_path_segment(&build.version);
        let filename = filename_from_url(url);
        let build_dir = self
            .location
            .root_dir
            .join("builds")
            .join(build.engine.as_str())
            .join(&safe_version);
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

        if let Some(existing) = self.resolve_build_for_instance(&instance)
            && let Some(bin) = &existing.binary_path
            && bin.exists()
        {
            return Ok(existing.id);
        }

        // Fetch live GitHub Releases so we have the real platform asset URL + SHA-256 digest
        let refresh_err = self.refresh_engine_releases(&instance.engine).err();

        // Pick a release with a real downloadable archive (preferring instance channel, falling back to any available)
        let candidate = self
            .builds
            .builds
            .iter()
            .find(|b| {
                b.engine == instance.engine
                    && b.channel == instance.channel
                    && b.download_url.as_deref().is_some_and(is_real_archive_url)
            })
            .or_else(|| {
                self.builds.builds.iter().find(|b| {
                    b.engine == instance.engine
                        && b.download_url.as_deref().is_some_and(is_real_archive_url)
                })
            })
            .cloned()
            .ok_or_else(|| match refresh_err {
                Some(err) => anyhow::anyhow!(
                    "No downloadable release archive found for engine '{}' (release check failed: {err}). Import a local binary or check your connection.",
                    instance.engine
                ),
                None => anyhow::anyhow!(
                    "No downloadable release archive found for engine '{}'. Import a local binary or check releases.",
                    instance.engine
                ),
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
        let mut build = self
            .resolve_build_for_instance(&instance)
            .ok_or_else(|| anyhow::anyhow!("No build available for engine {}", instance.engine))?;
        if build.resources_dir.as_ref().is_none_or(|d| !d.is_dir()) {
            let default_prep = crate::mc_install::prepared_resources_dir(
                &self.location.root_dir,
                &instance.engine,
                &build.version,
            );
            if crate::mc_install::check_prepared_resources(
                build.binary_path.as_deref(),
                &default_prep,
            ) {
                build.resources_dir = Some(default_prep);
            }
        }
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

    /// Polls any active game process for exit, records play time, and logs exit status hints.
    pub fn poll_active_game(&mut self) -> Option<(String, Option<i32>, u64)> {
        let proc = self.active_game.as_mut()?;
        match proc.try_wait() {
            Ok(Some(status)) => {
                let proc = self.active_game.take().expect("active_game was Some");
                let elapsed = proc.elapsed_secs();
                let code = status.code();
                if let Some(inst) = self
                    .instances
                    .instances
                    .iter_mut()
                    .find(|i| i.id == proc.instance_id)
                {
                    inst.play_time_secs += elapsed;
                    inst.last_played = Some(Utc::now());
                }
                match code {
                    Some(0) => self.log(
                        LogLevel::Info,
                        "launcher",
                        format!("Game exited normally after {elapsed}s."),
                    ),
                    Some(2) => self.log(
                        LogLevel::Error,
                        "launcher",
                        "Game refused command-line options (exit code 2). Check Console output for the rejected flag.",
                    ),
                    Some(c) if c == 1 || c == 101 => self.log(
                        LogLevel::Error,
                        "launcher",
                        format!("Game stopped with an error/panic (exit code {c}). Check Console output and crash-reports/."),
                    ),
                    _ => self.log(
                        LogLevel::Warn,
                        "launcher",
                        format!("Game exited with status {status} after {elapsed}s."),
                    ),
                }
                let _ = self.save_all();
                Some((proc.instance_id, code, elapsed))
            }
            Ok(None) => None,
            Err(err) => {
                let proc = self.active_game.take().expect("active_game was Some");
                let elapsed = proc.elapsed_secs();
                self.log(
                    LogLevel::Error,
                    "launcher",
                    format!("Failed to poll game process status: {err}"),
                );
                Some((proc.instance_id, None, elapsed))
            }
        }
    }

    pub fn stop_active_game(&mut self) -> Result<()> {
        if let Some(mut proc) = self.active_game.take() {
            let elapsed = proc.elapsed_secs();
            let inst_id = proc.instance_id.clone();
            proc.stop()?;
            if let Some(inst) = self
                .instances
                .instances
                .iter_mut()
                .find(|i| i.id == inst_id)
            {
                inst.play_time_secs += elapsed;
                inst.last_played = Some(Utc::now());
            }
            let _ = self.save_all();
            self.log(LogLevel::Info, "launcher", "Stopped running game process.");
        }
        Ok(())
    }

    /// Starts a managed dedicated server process in the background and streams its output to Console.
    pub fn start_server(&mut self, server_id: &str) -> Result<()> {
        if let Some(proc) = self.active_servers.get_mut(server_id)
            && proc.is_running()
        {
            anyhow::bail!("Server '{server_id}' is already running");
        }
        self.active_servers.remove(server_id);

        let srv = self
            .servers
            .servers
            .iter()
            .find(|s| s.id == server_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Server not found: {server_id}"))?;
        let adapter = self
            .engines
            .get(&srv.engine)
            .ok_or_else(|| anyhow::anyhow!("Engine adapter not registered: {}", srv.engine))?;
        let build = self
            .builds
            .latest_for(&srv.engine, BuildChannel::Stable)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No build available for engine {}", srv.engine))?;

        srv.write_config_files()?;
        let cmd = adapter.build_server_command(&srv.server_dir, &build, srv.settings.port)?;
        let proc = RunningProcess::spawn(server_id, &cmd, Arc::clone(&self.console))?;
        self.active_servers.insert(server_id.to_string(), proc);
        if let Some(srv_mut) = self.servers.servers.iter_mut().find(|s| s.id == server_id) {
            srv_mut.status = ServerStatus::Running;
        }
        let _ = self.save_all();
        Ok(())
    }

    /// Stops a running managed dedicated server process.
    pub fn stop_server(&mut self, server_id: &str) -> Result<()> {
        if let Some(mut proc) = self.active_servers.remove(server_id) {
            proc.stop()?;
            self.log(LogLevel::Info, "servers", format!("Stopped server '{server_id}'."));
        }
        if let Some(srv_mut) = self.servers.servers.iter_mut().find(|s| s.id == server_id) {
            srv_mut.status = ServerStatus::Stopped;
        }
        let _ = self.save_all();
        Ok(())
    }

    /// Checks running server processes for unexpected exits and updates their status.
    pub fn refresh_server_statuses(&mut self) -> bool {
        let mut exited: Vec<(String, bool)> = Vec::new();
        for (id, proc) in &mut self.active_servers {
            if let Ok(Some(status)) = proc.try_wait() {
                exited.push((id.clone(), status.success()));
            }
        }
        if exited.is_empty() {
            return false;
        }
        for (id, ok) in exited {
            self.active_servers.remove(&id);
            if let Some(srv_mut) = self.servers.servers.iter_mut().find(|s| s.id == id) {
                srv_mut.status = if ok {
                    ServerStatus::Stopped
                } else {
                    ServerStatus::Crashed
                };
            }
        }
        let _ = self.save_all();
        true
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

    /// Extracts privacy-scrubbed console log text ready to upload to mclo.gs.
    pub fn export_scrubbed_log(&self) -> Result<String> {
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
        Ok(scrubbed)
    }

    /// Scrubs private paths/usernames/player names and uploads the console log to mclo.gs.
    pub fn share_scrubbed_log(&self) -> Result<String> {
        let scrubbed = self.export_scrubbed_log()?;
        let url = upload_scrubbed_log_to_mclogs(&scrubbed)?;
        self.log(
            LogLevel::Info,
            "console",
            format!("Uploaded scrubbed log to verified URL: {url}"),
        );
        Ok(url)
    }

    /// Returns strictly offline curated entries without performing any network requests.
    pub fn curated_mods(&self, query: &str, kind: ModKind, engine: &EngineId) -> Vec<ModEntry> {
        let q = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for provider in &self.mod_providers {
            if provider.supported_kinds().contains(&kind) {
                for entry in provider.curated_catalog() {
                    if entry.kind == kind
                        && entry.compatible_engines.contains(engine)
                        && (q.is_empty()
                            || entry.name.to_ascii_lowercase().contains(&q)
                            || entry.summary.to_ascii_lowercase().contains(&q)
                            || entry.id.to_ascii_lowercase().contains(&q))
                    {
                        results.push(entry);
                    }
                }
            }
        }
        results
    }

    pub fn discover_mods(&self, query: &str, kind: ModKind, engine: &EngineId) -> Vec<ModEntry> {
        let mut results = Vec::new();
        for provider in &self.mod_providers {
            if provider.supported_kinds().contains(&kind)
                && let Ok(items) = provider.search(query, kind, engine)
            {
                results.extend(items);
            }
        }
        results
    }

    pub fn detect_minecraft_installations(&self) -> Vec<crate::mc_install::DetectedMinecraftInstall> {
        crate::mc_install::detect_minecraft_installations(
            self.settings.minecraft_install_dir.as_deref(),
        )
    }

    pub fn prepare_selected_instance_resources(
        &mut self,
        minecraft_dir: Option<&std::path::Path>,
        server_jar: Option<&std::path::Path>,
    ) -> Result<PathBuf> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let build = self
            .resolve_build_for_instance(&instance)
            .ok_or_else(|| anyhow::anyhow!("No build installed for engine {}", instance.engine))?;
        let client_binary = build.binary_path.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "Build {} has no client binary yet. Download or import a release first.",
                build.version
            )
        })?;
        let mc_dir = minecraft_dir.or(self.settings.minecraft_install_dir.as_deref());
        let output_dir = crate::mc_install::prepare_engine_resources(
            &client_binary,
            &instance.engine,
            &build.version,
            mc_dir,
            server_jar,
            None,
            &self.location.root_dir,
            Arc::clone(&self.console),
        )?;
        if let Some(b) = self
            .builds
            .builds
            .iter_mut()
            .find(|b| b.engine == build.engine && b.version == build.version)
        {
            b.prepared = true;
            b.resources_dir = Some(output_dir.clone());
        }
        self.save_all()?;
        Ok(output_dir)
    }

    pub fn import_minecraft_into_selected(&mut self, mc_instance_dir: &std::path::Path) -> Result<usize> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let count = crate::mc_install::import_minecraft_content(mc_instance_dir, &instance)?;
        self.log(
            LogLevel::Info,
            "import",
            format!(
                "Imported {count} file(s) from {} into '{}'",
                mc_instance_dir.display(),
                instance.name
            ),
        );
        Ok(count)
    }

    pub fn install_mod_into_selected(&mut self, entry: &ModEntry) -> Result<ModEntry> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let installed =
            crate::net::install_mod_entry(entry, &instance.game_dir, &instance.engine)?;
        self.log(
            LogLevel::Info,
            "mods",
            format!(
                "Installed '{}' into '{}'",
                installed.name, instance.name
            ),
        );
        Ok(installed)
    }

    pub fn backup_server(&mut self, server_id: &str) -> Result<crate::servers::ServerBackup> {
        let srv = self
            .servers
            .servers
            .iter_mut()
            .find(|s| s.id == server_id)
            .ok_or_else(|| anyhow::anyhow!("Server not found: {server_id}"))?;
        let backup = srv.backup_server()?;
        self.save_all()?;
        self.log(
            LogLevel::Info,
            "server",
            format!("Created server backup {}", backup.filename),
        );
        Ok(backup)
    }

    pub fn import_local_build(
        &mut self,
        source_path: &std::path::Path,
        engine: &EngineId,
    ) -> Result<crate::builds::GameBuild> {
        let root = self.data_root();
        let build = self.builds.import_local_build(engine.clone(), source_path, &root)?;
        self.save_all()?;
        self.log(
            LogLevel::Info,
            "builds",
            format!("Imported local build {} for {}", build.version, build.engine),
        );
        Ok(build)
    }

    pub fn screenshots_for_selected(&self) -> Vec<crate::screenshots::ScreenshotEntry> {
        self.instances
            .selected()
            .map(|inst| crate::screenshots::list_screenshots(&inst.game_dir))
            .unwrap_or_default()
    }

    pub fn instance_delete(&mut self, id: &str) -> Result<()> {
        if self.instances.instances.len() <= 1 {
            anyhow::bail!("Cannot delete the last remaining instance");
        }
        let pos = self
            .instances
            .instances
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {id}"))?;
        let removed = self.instances.instances.remove(pos);
        if removed.game_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&removed.game_dir);
        }
        if self.instances.selected_instance_id.as_deref() == Some(id) {
            self.instances.selected_instance_id =
                self.instances.instances.first().map(|i| i.id.clone());
        }
        self.save_all()?;
        self.log(
            LogLevel::Info,
            "instances",
            format!("Deleted instance '{}'", removed.name),
        );
        Ok(())
    }

    pub fn instance_rename(&mut self, id: &str, new_name: &str) -> Result<()> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Instance name cannot be empty");
        }
        let inst = self
            .instances
            .instances
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {id}"))?;
        inst.name = trimmed.to_string();
        let name_copy = inst.name.clone();
        self.save_all()?;
        self.log(
            LogLevel::Info,
            "instances",
            format!("Renamed instance to '{name_copy}'"),
        );
        Ok(())
    }

    pub fn search_live_modrinth(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>> {
        search_modrinth_packs(query, kind, engine)
    }

    pub fn installed_mods(&self, instance: &Instance, kind: ModKind) -> Vec<ModEntry> {
        scan_installed(&instance.game_dir, &instance.engine, kind)
    }

    /// Scans all mod/pack directories for `instance` without eager SHA-256 hashing.
    pub fn installed_all_mods(&self, instance: &Instance) -> Vec<ModEntry> {
        let mut items = Vec::new();
        for kind in [
            ModKind::NativeMod,
            ModKind::ResourcePack,
            ModKind::ShaderPack,
            ModKind::DataPack,
        ] {
            items.extend(scan_installed_metadata(
                &instance.game_dir,
                &instance.engine,
                kind,
            ));
        }
        items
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
