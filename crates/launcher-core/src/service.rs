//! High-level decoupled facade used by both the GPUI MD3E UI and the CLI.

use crate::builds::{BuildCatalog, BuildChannel, GameBuild, is_real_archive_url};
use crate::console::{LogBuffer, LogLevel};
use crate::engine::{EngineId, EngineRegistry, LaunchCommand};
use crate::instance::{Instance, InstanceStore};
use crate::mods::{ModEntry, ModKind, ModProvider, scan_installed, scan_installed_metadata};
use crate::native_mods::{
    NativeBuildCancellation, NativeBuildOptions, NativeBuildOutcome, NativeBuildStep,
    NativeCheckReport, NativeModStatus,
};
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
        let base_binary = build.binary_path.clone();
        if build.resources_dir.as_ref().is_none_or(|d| !d.is_dir()) {
            let default_prep = crate::mc_install::prepared_resources_dir(
                &self.location.root_dir,
                &instance.engine,
                &build.version,
            );
            if crate::mc_install::check_prepared_resources(
                base_binary.as_deref(),
                &default_prep,
            ) {
                build.resources_dir = Some(default_prep);
            } else if let Some(parent) = base_binary.as_deref().and_then(|p| p.parent()) {
                let sibling_res = parent.join("resources");
                if sibling_res.is_dir() {
                    build.resources_dir = Some(sibling_res);
                } else if let Some(horizon_res) = crate::mc_install::find_horizon_local_resources(parent) {
                    build.resources_dir = Some(horizon_res);
                }
            }
        }
        if let Some(native_bin) = crate::native_mods::resolve_native_binary_if_ready(
            &self.location.root_dir,
            &instance,
            &build,
        ) {
            build.binary_path = Some(native_bin.clone());
            self.log(
                LogLevel::Info,
                "native",
                format!("Using compiled native mod binary: {}", native_bin.display()),
            );
        }
        let profile = self
            .profiles
            .active()
            .cloned()
            .unwrap_or_else(|| LocalProfile::new("Player"));

        let mut launch_options = instance.launch_options.clone();
        for (k, v) in &self.settings.env_vars {
            launch_options
                .env_vars
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }

        let cmd = adapter.build_client_command(
            &instance,
            &build,
            &profile,
            &launch_options,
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

    pub fn native_mod_status(&self, instance_id: &str) -> Result<NativeModStatus> {
        let instance = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;
        let Some(build) = self.resolve_build_for_instance(&instance) else {
            return Ok(NativeModStatus::NoNativeMods);
        };
        Ok(crate::native_mods::instance_native_status(
            &self.location.root_dir,
            &instance,
            &build,
        ))
    }

    pub fn check_native_mods(&self, instance_id: &str) -> Result<NativeCheckReport> {
        let instance = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;
        let build = self
            .resolve_build_for_instance(&instance)
            .ok_or_else(|| anyhow::anyhow!("No build available for engine {}", instance.engine))?;
        crate::native_mods::check_instance_native_mods(
            &self.location.root_dir,
            &instance,
            &build,
            &NativeBuildCancellation::new(),
            &self.console,
        )
    }

    pub fn build_native_mods(
        &mut self,
        instance_id: &str,
        options: NativeBuildOptions,
        cancel: NativeBuildCancellation,
        on_step: impl Fn(NativeBuildStep),
    ) -> Result<NativeBuildOutcome> {
        let _ = self.ensure_instance_build_installed(instance_id)?;
        let instance = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;
        let build = self
            .resolve_build_for_instance(&instance)
            .ok_or_else(|| anyhow::anyhow!("No build available for engine {}", instance.engine))?;
        crate::native_mods::build_instance_native_mods(
            &self.location.root_dir,
            &instance,
            &build,
            &options,
            &cancel,
            &on_step,
            &self.console,
        )
    }

    pub fn import_local_native_mod_into_selected(
        &mut self,
        source: &std::path::Path,
    ) -> Result<ModEntry> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let imported =
            crate::net::import_local_native_mod(source, &instance.game_dir, &instance.engine)?;
        self.log(
            LogLevel::Info,
            "native",
            format!(
                "Imported native mod '{}' ({}) into '{}'",
                imported.name, imported.id, instance.name
            ),
        );
        Ok(imported)
    }

    /// Ensures the engine binary is installed (downloading & verifying SHA-256 if needed),
    /// compiles native mods if enabled and pending when `build_native_if_needed` is true,
    /// then spawns the game client process and streams its stdout/stderr into the Console buffer.
    pub fn launch_instance_with_options(
        &mut self,
        instance_id: &str,
        world: Option<&str>,
        build_native_if_needed: bool,
    ) -> Result<()> {
        let _ = self.ensure_instance_build_installed(instance_id)?;
        if build_native_if_needed
            && matches!(
                self.native_mod_status(instance_id),
                Ok(NativeModStatus::NeedsBuild { .. })
            )
        {
            self.build_native_mods(
                instance_id,
                NativeBuildOptions::default(),
                NativeBuildCancellation::new(),
                |_| {},
            )?;
        }
        let cmd = self.prepare_launch_command(instance_id, world)?;
        let proc = RunningProcess::spawn(instance_id, &cmd, Arc::clone(&self.console))?;
        self.active_game = Some(proc);
        Ok(())
    }

    /// Ensures the engine binary is installed (downloading & verifying SHA-256 if needed),
    /// then spawns the game client process and streams its stdout/stderr into the Console buffer.
    pub fn launch_instance(&mut self, instance_id: &str, world: Option<&str>) -> Result<()> {
        self.launch_instance_with_options(instance_id, world, true)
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
        let mut cmd = adapter.build_server_command(&srv.server_dir, &build, srv.settings.port)?;
        for (k, v) in &self.settings.env_vars {
            cmd.env.insert(k.clone(), v.clone());
        }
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
            ModKind::ContentMod,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineAdapter, EngineCapabilities, PreparePlan};
    use crate::instance::LaunchOptions;
    use crate::native_mods::publish::{
        BuiltModRecord, NativeBuildRecord, VerifiedBuildOutputs, VerifiedLibrary, publish_native_build,
    };
    use crate::native_mods::tool::{LibraryKind, LibraryRecord};
    use crate::native_mods::{NativeTarget, enabled_native_mods_for_target};
    use std::io::Write;

    struct DummySunriseAdapter;

    impl EngineAdapter for DummySunriseAdapter {
        fn id(&self) -> EngineId {
            EngineId::new("sunrise")
        }
        fn display_name(&self) -> &str {
            "Dummy Sunrise"
        }
        fn description(&self) -> &str {
            "Test adapter"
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
                mod_file_extension: ".smod".into(),
            }
        }
        fn available_channels(&self) -> Vec<BuildChannel> {
            vec![BuildChannel::Dev]
        }
        fn default_builds(&self) -> Vec<GameBuild> {
            vec![]
        }
        fn plan_prepare(
            &self,
            build: &GameBuild,
            minecraft_dir: Option<&std::path::Path>,
            data_root: &std::path::Path,
        ) -> PreparePlan {
            PreparePlan {
                engine: self.id(),
                build_version: build.version.clone(),
                source_minecraft_dir: minecraft_dir.map(std::path::Path::to_path_buf),
                target_assets_dir: data_root.to_path_buf(),
                steps: vec![],
            }
        }
        fn build_client_command(
            &self,
            instance: &Instance,
            build: &GameBuild,
            _profile: &LocalProfile,
            options: &LaunchOptions,
            _world_to_join: Option<&str>,
        ) -> Result<LaunchCommand> {
            let program = build
                .binary_path
                .clone()
                .unwrap_or_else(|| PathBuf::from("sunrise-client"));
            let mut args = Vec::new();
            if let Some(res) = build.resources_dir.as_ref().filter(|p| p.is_dir()) {
                args.push("--resources".into());
                args.push(res.to_string_lossy().to_string());
            }
            let (env, wrapper_command) = options.resolved_env_and_wrapper();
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
            server_dir: &std::path::Path,
            _build: &GameBuild,
            _port: u16,
        ) -> Result<LaunchCommand> {
            Ok(LaunchCommand {
                program: PathBuf::from("sunrise-server"),
                args: vec![],
                env: HashMap::new(),
                working_dir: server_dir.to_path_buf(),
                pre_launch_command: None,
                wrapper_command: None,
            })
        }
    }

    #[test]
    fn prepare_launch_command_uses_published_native_binary_and_preserves_base_resources() {
        let root = std::env::temp_dir().join(format!("sunrise-svc-native-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();

        let base_dir = root.join("builds/sunrise/dev-2026-12-02-814d486/extracted");
        let base_res_dir = base_dir.join("resources");
        std::fs::create_dir_all(&base_res_dir).unwrap();
        let base_bin = base_dir.join("sunrise-client");
        std::fs::write(&base_bin, b"base-bin").unwrap();

        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let inst = Instance::new("Native Svc", "Default", EngineId::new("sunrise"), &root);
        let smod_path = inst
            .game_dir
            .join(ModKind::NativeMod.folder_name(&inst.engine))
            .join("demo.smod");
        std::fs::create_dir_all(smod_path.parent().unwrap()).unwrap();
        {
            let f = std::fs::File::create(&smod_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("sunrise-mod.toml", opts).unwrap();
            zw.write_all(
                format!(
                    "id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n[native]\ngame = '26.3'\nsunrise = '{commit}'\n"
                )
                .as_bytes(),
            )
            .unwrap();
            zw.start_file("Cargo.toml", opts).unwrap();
            zw.write_all(b"[package]\nname = 'demo'\nversion = '1.0.0'\n").unwrap();
            zw.finish().unwrap();
        }

        let bundles =
            enabled_native_mods_for_target(&inst.game_dir, &inst.engine, NativeTarget::Client);
        let digest = bundles[0].content_digest.clone();
        let src_bin = root.join("src-native-bin");
        let src_lib = root.join("libdemo.so");
        std::fs::write(&src_bin, b"native-bin").unwrap();
        std::fs::write(&src_lib, b"so").unwrap();
        let verified = VerifiedBuildOutputs {
            binary: src_bin.clone(),
            binary_sha256: crate::security::sha256_file(&src_bin).unwrap(),
            libraries: vec![VerifiedLibrary {
                file_name: "libdemo.so".into(),
                source: src_lib.clone(),
                sha256: crate::security::sha256_file(&src_lib).unwrap(),
            }],
            packages: vec![],
        };
        let rec = NativeBuildRecord {
            build_key: "native-1122334455667788".into(),
            engine: "sunrise".into(),
            base: "dev-2026-12-02-814d486".into(),
            commit: commit.into(),
            rust: "1.99.1".into(),
            rust_target: "x86_64-unknown-linux-gnu".into(),
            route: "prebuilt-api".into(),
            target: "client".into(),
            mixins: "e".repeat(40),
            libraries: vec![LibraryRecord {
                file: "libdemo.so".into(),
                sha256: verified.libraries[0].sha256.clone(),
                kind: LibraryKind::Mod,
                mod_id: "demo".into(),
                identity: "id".into(),
            }],
            mods: vec![BuiltModRecord {
                id: "demo".into(),
                version: "1.0.0".into(),
                sha256: digest.clone(),
                internals: serde_json::json!([]),
            }],
            left_out: vec![],
            requested_digests: std::collections::BTreeMap::from([("demo".into(), digest)]),
            built_at: Utc::now(),
            secs: 1,
        };
        let pub_dir = root.join("builds/sunrise/native-1122334455667788");
        let published_bin = publish_native_build(
            &pub_dir,
            None,
            &inst.engine,
            NativeTarget::Client,
            &verified,
            &bundles,
            &rec,
        )
        .unwrap();

        let base_build = GameBuild {
            id: "sunrise:dev-2026-12-02-814d486".into(),
            engine: EngineId::new("sunrise"),
            version: "dev-2026-12-02-814d486".into(),
            channel: BuildChannel::Dev,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(base_bin),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: Some(commit.into()),
            published_at: None,
        };

        let mut engines = EngineRegistry::new();
        engines.register(Arc::new(DummySunriseAdapter));
        let profile = LocalProfile::new("Player");
        let mut service = LauncherService {
            location: DataLocation {
                root_dir: root.clone(),
            },
            engines,
            mod_providers: vec![],
            settings: LauncherSettings::default(),
            profiles: ProfileStore {
                active_profile_id: Some(profile.id.clone()),
                profiles: vec![profile],
            },
            instances: InstanceStore {
                selected_instance_id: Some(inst.id.clone()),
                instances: vec![inst.clone()],
            },
            builds: BuildCatalog {
                builds: vec![base_build],
            },
            servers: ServerStore::default(),
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };

        let cmd = service.prepare_launch_command(&inst.id, None).unwrap();
        assert_eq!(cmd.program, published_bin);
        let res_idx = cmd.args.iter().position(|a| a == "--resources").unwrap();
        assert_eq!(
            PathBuf::from(&cmd.args[res_idx + 1]),
            base_res_dir
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_launch_merges_global_and_instance_env_vars() {
        let root = std::env::temp_dir().join(format!("sunrise-env-test-{}", uuid::Uuid::new_v4()));
        let mut inst = Instance::new("EnvTest", "Default", EngineId::new("sunrise"), &root);
        inst.launch_options
            .env_vars
            .insert("RUST_LOG".into(), "trace".into());

        let base_build = GameBuild {
            id: "sunrise:1.4.1".into(),
            engine: EngineId::new("sunrise"),
            version: "1.4.1".into(),
            channel: BuildChannel::Stable,
            installed: true,
            prepared: true,
            extras_enabled: true,
            binary_path: Some(root.join("sunrise-client")),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: None,
            published_at: None,
        };

        let mut settings = LauncherSettings::default();
        settings.env_vars.insert("RUST_LOG".into(), "debug".into());
        settings.env_vars.insert("RUST_BACKTRACE".into(), "1".into());

        let mut engines = EngineRegistry::new();
        engines.register(Arc::new(DummySunriseAdapter));
        let profile = LocalProfile::new("Player");
        let mut service = LauncherService {
            location: DataLocation {
                root_dir: root.clone(),
            },
            engines,
            mod_providers: vec![],
            settings,
            profiles: ProfileStore {
                active_profile_id: Some(profile.id.clone()),
                profiles: vec![profile],
            },
            instances: InstanceStore {
                selected_instance_id: Some(inst.id.clone()),
                instances: vec![inst.clone()],
            },
            builds: BuildCatalog {
                builds: vec![base_build],
            },
            servers: ServerStore::default(),
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };

        let cmd = service.prepare_launch_command(&inst.id, None).unwrap();
        assert_eq!(cmd.env.get("RUST_BACKTRACE").map(String::as_str), Some("1"));
        assert_eq!(cmd.env.get("RUST_LOG").map(String::as_str), Some("trace"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
