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

        let expected_sha = build
            .sha256
            .clone()
            .or_else(|| crate::net::resolve_github_release_sha256(url));
        let sha256 = download_verified_file(url, &archive_path, expected_sha.as_deref(), None)?;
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

        // Fetch live GitHub Releases / Horizon dist so we have the real platform asset URL + SHA-256 digest
        let refresh_err = self.refresh_engine_releases(&instance.engine).err();

        // Prefer the instance's pinned version if downloadable, then channel latest, then any downloadable build.
        let candidate = instance
            .pinned_version
            .as_deref()
            .and_then(|pin| {
                self.builds.builds.iter().find(|b| {
                    b.engine == instance.engine
                        && b.version == pin
                        && b.download_url.as_deref().is_some_and(is_real_archive_url)
                })
            })
            .or_else(|| {
                self.builds.builds.iter().find(|b| {
                    b.engine == instance.engine
                        && b.channel == instance.channel
                        && b.download_url.as_deref().is_some_and(is_real_archive_url)
                })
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

    fn resolve_build_resources_dir(
        &self,
        engine: &EngineId,
        build: &GameBuild,
        run_check_cli: bool,
    ) -> Option<PathBuf> {
        if let Some(dir) = build.resources_dir.as_ref().filter(|d| d.is_dir()) {
            return Some(dir.clone());
        }
        let base_binary = build.binary_path.as_deref();
        let default_prep = crate::mc_install::prepared_resources_dir(
            &self.location.root_dir,
            engine,
            &build.version,
        );
        let prep_ready = if run_check_cli {
            crate::mc_install::check_prepared_resources(base_binary, &default_prep)
        } else {
            default_prep.is_dir()
                && [
                    "horizon-resources.json",
                    "horizon-data.bin",
                    "sunrise-resources.json",
                    "sunrise-data.bin",
                ]
                .iter()
                .any(|marker| default_prep.join(marker).is_file())
        };
        if prep_ready {
            return Some(default_prep);
        }
        if let Some(parent) = base_binary.and_then(|p| p.parent()) {
            let sibling_res = parent.join("resources");
            if sibling_res.is_dir() {
                return Some(sibling_res);
            }
            if let Some(horizon_res) = crate::mc_install::find_horizon_local_resources(parent) {
                return Some(horizon_res);
            }
        }
        None
    }

    /// Fast, non-spawning check for whether `build` has prepared resources available on disk.
    pub fn has_prepared_resources(&self, build: &GameBuild) -> bool {
        build.prepared
            || self
                .resolve_build_resources_dir(&build.engine, build, false)
                .is_some()
    }

    pub fn prepare_launch_command(
        &mut self,
        instance_id: &str,
        world: Option<&str>,
    ) -> Result<LaunchCommand> {
        self.prepare_launch_command_with_env(instance_id, world, &[])
    }

    pub fn prepare_launch_command_with_env(
        &mut self,
        instance_id: &str,
        world: Option<&str>,
        extra_env: &[(String, String)],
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
            build.resources_dir = self.resolve_build_resources_dir(&instance.engine, &build, true);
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
        for (k, v) in extra_env {
            launch_options.env_vars.insert(k.clone(), v.clone());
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

    pub fn import_local_mod_into_selected(
        &mut self,
        source: &std::path::Path,
        preferred_kind: Option<ModKind>,
    ) -> Result<ModEntry> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let imported = crate::mods::import_local_mod(
            source,
            &instance.game_dir,
            &instance.engine,
            preferred_kind,
        )?;
        self.log(
            LogLevel::Info,
            "mods",
            format!(
                "Imported {} '{}' ({}) into '{}'",
                imported.kind.label(),
                imported.name,
                imported.id,
                instance.name
            ),
        );
        Ok(imported)
    }

    pub fn import_local_mods_into_selected(
        &mut self,
        sources: &[PathBuf],
        preferred_kind: Option<ModKind>,
    ) -> Result<crate::mods::BatchModImportReport> {
        let instance = self
            .instances
            .selected()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
        let report = crate::mods::import_local_mods(
            sources,
            &instance.game_dir,
            &instance.engine,
            preferred_kind,
        );
        for entry in &report.imported {
            self.log(
                LogLevel::Info,
                "mods",
                format!(
                    "Imported {} '{}' ({}) into '{}'",
                    entry.kind.label(),
                    entry.name,
                    entry.id,
                    instance.name
                ),
            );
        }
        for (path, err) in &report.failed {
            self.log(
                LogLevel::Warn,
                "mods",
                format!("Failed to import '{}': {err}", path.display()),
            );
        }
        Ok(report)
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
        self.launch_instance_with_env(instance_id, world, build_native_if_needed, &[])
    }

    /// Launches an instance with transient environment overrides that are not persisted to disk.
    pub fn launch_instance_with_env(
        &mut self,
        instance_id: &str,
        world: Option<&str>,
        build_native_if_needed: bool,
        extra_env: &[(String, String)],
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
        let cmd = self.prepare_launch_command_with_env(instance_id, world, extra_env)?;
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
        let preferred_channel = if srv.engine.as_str() == "horizon" {
            BuildChannel::Nightly
        } else {
            BuildChannel::Stable
        };
        let mut build = select_installed_server_build(&self.builds.builds, &srv.engine, preferred_channel)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No installed build found for engine '{}'. Download or import a build first.",
                    srv.engine
                )
            })?;

        if build.resources_dir.as_ref().is_none_or(|d| !d.is_dir()) {
            build.resources_dir = self.resolve_build_resources_dir(&srv.engine, &build, true);
        }

        srv.write_config_files_with_engine(
            build.binary_path.as_deref(),
            build.resources_dir.as_deref(),
        )?;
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
        let mut secrets: Vec<&str> = Vec::new();
        if let Some(tok) = self
            .settings
            .github_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            secrets.push(tok);
        }
        let scrubbed = self
            .console
            .lock()
            .map_err(|_| anyhow::anyhow!("Console lock poisoned"))?
            .export_scrubbed_with_secrets(&refs, &secrets);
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

    /// Returns `true` if any game client or managed dedicated server is currently running.
    pub fn has_running_processes(&self) -> bool {
        self.active_game.is_some() || !self.active_servers.is_empty()
    }

    /// Relocates the launcher data folder to `new_root` and rewrites stored absolute paths
    /// pointing inside the old root before persisting all store JSON files.
    pub fn relocate_data_folder(&mut self, new_root: &std::path::Path) -> Result<()> {
        let pointer = DataLocation::pointer_file();
        self.relocate_data_folder_with_pointer(new_root, &pointer)
    }

    pub fn relocate_data_folder_with_pointer(
        &mut self,
        new_root: &std::path::Path,
        pointer_file: &std::path::Path,
    ) -> Result<()> {
        let _ = self.poll_active_game();
        self.refresh_server_statuses();
        if self.has_running_processes() {
            anyhow::bail!(
                "Cannot relocate data folder while a game client or managed server is running; stop active processes first"
            );
        }
        let old_root = self.location.root_dir.clone();
        self.location
            .relocate_to_with_pointer(new_root, pointer_file)?;
        let new_root = self.location.root_dir.clone();

        let rewrite = |path: &mut PathBuf| {
            if let Ok(rel) = path.strip_prefix(&old_root) {
                *path = new_root.join(rel);
            }
        };
        for inst in &mut self.instances.instances {
            rewrite(&mut inst.game_dir);
        }
        for srv in &mut self.servers.servers {
            rewrite(&mut srv.server_dir);
        }
        for build in &mut self.builds.builds {
            if let Some(bin) = &mut build.binary_path {
                rewrite(bin);
            }
            if let Some(res) = &mut build.resources_dir {
                rewrite(res);
            }
        }
        for profile in &mut self.profiles.profiles {
            if let Some(skin) = &mut profile.active_skin {
                rewrite(skin);
            }
        }
        self.save_all()?;
        self.log(
            LogLevel::Info,
            "storage",
            format!(
                "Relocated data folder from {} to {}",
                old_root.display(),
                new_root.display()
            ),
        );
        Ok(())
    }

    /// Prepares metadata for duplicating an instance so file copying can run on a worker thread.
    pub fn prepare_instance_duplicate(&self, id: &str) -> Result<(String, PathBuf, Instance)> {
        let src = self
            .instances
            .instances
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Instance not found: {id}"))?;
        let mut dup = Instance::new(
            format!("{} (Copy)", src.name),
            src.group.clone(),
            src.engine.clone(),
            &self.location.root_dir,
        );
        dup.channel = src.channel;
        dup.pinned_version = src.pinned_version.clone();
        dup.icon_color_hex = src.icon_color_hex.clone();
        dup.icon_symbol = src.icon_symbol.clone();
        dup.launch_options = src.launch_options.clone();
        Ok((src.name, src.game_dir, dup))
    }

    /// Copies instance files (skipping root-level `logs`, `cache`, `backups`, and symlinks),
    /// removing `dst_dir` if copying fails so no partial orphaned directory is left behind.
    pub fn copy_instance_files(src_dir: &std::path::Path, dst_dir: &std::path::Path) -> Result<()> {
        std::fs::create_dir_all(dst_dir)?;
        if src_dir.is_dir()
            && let Err(err) = copy_instance_dir_filtered(src_dir, dst_dir)
        {
            let _ = std::fs::remove_dir_all(dst_dir);
            return Err(err);
        }
        Ok(())
    }

    /// Registers a prepared and copied duplicate instance and persists stores.
    pub fn commit_duplicated_instance(&mut self, src_name: &str, dup: Instance) -> Result<Instance> {
        let prev_selected = self.instances.selected_instance_id.clone();
        self.instances.selected_instance_id = Some(dup.id.clone());
        self.instances.instances.push(dup.clone());
        if let Err(err) = self.save_all() {
            self.instances.instances.pop();
            self.instances.selected_instance_id = prev_selected;
            return Err(err);
        }
        self.log(
            LogLevel::Info,
            "instances",
            format!("Duplicated '{}' -> '{}'", src_name, dup.name),
        );
        Ok(dup)
    }

    /// Duplicates an instance's metadata (`channel`, `pinned_version`, `launch_options`, icons)
    /// and game folder contents (skipping symlinks and root-level `logs`, `cache`, and `backups`).
    pub fn instance_duplicate(&mut self, id: &str) -> Result<Instance> {
        let (src_name, src_dir, dup) = self.prepare_instance_duplicate(id)?;
        Self::copy_instance_files(&src_dir, &dup.game_dir)?;
        self.commit_duplicated_instance(&src_name, dup)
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
        if self.engines.get(&engine).is_none() {
            let known: Vec<String> = self
                .engines
                .list()
                .iter()
                .map(|e| e.id().to_string())
                .collect();
            anyhow::bail!(
                "Unknown engine '{engine}'. Registered engines: {}",
                known.join(", ")
            );
        }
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

fn select_installed_server_build<'a>(
    builds: &'a [GameBuild],
    engine: &EngineId,
    preferred_channel: BuildChannel,
) -> Option<&'a GameBuild> {
    let best_in = |channel: Option<BuildChannel>| {
        builds
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                &b.engine == engine
                    && channel.is_none_or(|ch| b.channel == ch)
                    && b.installed
                    && b.binary_path.as_ref().is_some_and(|p| p.is_file())
            })
            .max_by_key(|(idx, b)| (b.published_at, std::cmp::Reverse(*idx)))
            .map(|(_, b)| b)
    };
    best_in(Some(preferred_channel)).or_else(|| best_in(None))
}

fn copy_instance_dir_filtered(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    copy_instance_dir_filtered_at_depth(src, dst, 0)
}

fn copy_instance_dir_filtered_at_depth(
    src: &std::path::Path,
    dst: &std::path::Path,
    depth: usize,
) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if depth == 0 && matches!(name_str.as_ref(), "logs" | "cache" | "backups") {
            continue;
        }
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let out = dst.join(&name);
        if meta.is_dir() {
            copy_instance_dir_filtered_at_depth(&p, &out, depth + 1)?;
        } else if meta.is_file() {
            std::fs::copy(&p, &out)?;
        }
    }
    Ok(())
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
            horizon: None,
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

    #[test]
    fn relocate_data_folder_rewrites_and_persists_paths() {
        let old_root = std::env::temp_dir().join(format!("sunrise-reloc-old-{}", uuid::Uuid::new_v4()));
        let new_root = std::env::temp_dir().join(format!("sunrise-reloc-new-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&old_root).unwrap();

        let mut inst = Instance::new("Main", "Default", EngineId::new("sunrise"), &old_root);
        std::fs::create_dir_all(&inst.game_dir).unwrap();
        let skin = old_root.join("skins/p1.png");
        std::fs::create_dir_all(skin.parent().unwrap()).unwrap();
        std::fs::write(&skin, b"png").unwrap();

        let mut profile = LocalProfile::new("Player");
        profile.active_skin = Some(skin.clone());

        let srv = crate::servers::ManagedServer::new("Srv", EngineId::new("sunrise"), &old_root);
        std::fs::create_dir_all(&srv.server_dir).unwrap();
        let build = GameBuild {
            id: "sunrise:v1".into(),
            engine: EngineId::new("sunrise"),
            version: "v1".into(),
            channel: BuildChannel::Stable,
            installed: true,
            prepared: true,
            extras_enabled: true,
            binary_path: Some(old_root.join("builds/sunrise/v1/sunrise-client")),
            resources_dir: Some(old_root.join("resources/sunrise/v1")),
            download_url: None,
            sha256: None,
            commit: None,
            published_at: None,
        };
        std::fs::create_dir_all(build.resources_dir.as_ref().unwrap()).unwrap();
        std::fs::create_dir_all(build.binary_path.as_ref().unwrap().parent().unwrap()).unwrap();
        std::fs::write(build.binary_path.as_ref().unwrap(), b"bin").unwrap();
        inst.pinned_version = Some("v1".into());

        let mut service = LauncherService {
            location: DataLocation {
                root_dir: old_root.clone(),
            },
            engines: EngineRegistry::new(),
            mod_providers: vec![],
            settings: LauncherSettings::default(),
            profiles: ProfileStore {
                active_profile_id: Some(profile.id.clone()),
                profiles: vec![profile],
            },
            instances: InstanceStore {
                selected_instance_id: Some(inst.id.clone()),
                instances: vec![inst],
            },
            builds: BuildCatalog {
                builds: vec![build],
            },
            servers: ServerStore { servers: vec![srv] },
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };

        let pointer_file = std::env::temp_dir().join(format!(
            "sunrise-reloc-pointer-{}.json",
            uuid::Uuid::new_v4()
        ));
        service
            .relocate_data_folder_with_pointer(&new_root, &pointer_file)
            .unwrap();
        let expected_root = service.location.root_dir.clone();
        assert!(service.instances.instances[0].game_dir.starts_with(&expected_root));
        assert!(service.servers.servers[0].server_dir.starts_with(&expected_root));
        assert!(service.builds.builds[0].binary_path.as_ref().unwrap().starts_with(&expected_root));
        assert!(service.builds.builds[0].resources_dir.as_ref().unwrap().starts_with(&expected_root));
        assert!(service.profiles.profiles[0].active_skin.as_ref().unwrap().starts_with(&expected_root));

        let persisted: InstanceStore =
            serde_json::from_slice(&std::fs::read(expected_root.join("instances.json")).unwrap()).unwrap();
        assert!(persisted.instances[0].game_dir.starts_with(&expected_root));

        let _ = std::fs::remove_file(&pointer_file);
        let _ = std::fs::remove_dir_all(&old_root);
        let _ = std::fs::remove_dir_all(&new_root);
    }

    #[test]
    fn instance_duplicate_copies_config_and_files_skipping_logs_and_cache() {
        let root = std::env::temp_dir().join(format!("sunrise-dup-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut src = Instance::new("Orig", "Grp", EngineId::new("horizon"), &root);
        src.pinned_version = Some("nightly-2026-12-20-c666da0".into());
        src.launch_options.env_vars.insert("FOO".into(), "BAR".into());
        src.launch_options.linux_tools.mangohud = true;
        std::fs::create_dir_all(src.game_dir.join("logs")).unwrap();
        std::fs::create_dir_all(src.game_dir.join("saves/cache")).unwrap();
        std::fs::write(src.game_dir.join("saves/cache/level.dat"), b"world").unwrap();
        std::fs::create_dir_all(src.game_dir.join("cache")).unwrap();
        std::fs::create_dir_all(src.game_dir.join("saves/w1")).unwrap();
        std::fs::write(src.game_dir.join("options.txt"), b"fov:100").unwrap();
        std::fs::write(src.game_dir.join("saves/w1/level.dat"), b"world").unwrap();
        std::fs::write(src.game_dir.join("logs/latest.log"), b"log").unwrap();
        std::fs::write(src.game_dir.join("cache/tmp.bin"), b"cache").unwrap();

        let mut service = LauncherService {
            location: DataLocation {
                root_dir: root.clone(),
            },
            engines: EngineRegistry::new(),
            mod_providers: vec![],
            settings: LauncherSettings::default(),
            profiles: ProfileStore {
                active_profile_id: None,
                profiles: vec![],
            },
            instances: InstanceStore {
                selected_instance_id: Some(src.id.clone()),
                instances: vec![src.clone()],
            },
            builds: BuildCatalog::default(),
            servers: ServerStore::default(),
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };

        let dup = service.instance_duplicate(&src.id).unwrap();
        assert_eq!(dup.channel, BuildChannel::Nightly);
        assert_eq!(dup.pinned_version, src.pinned_version);
        assert_eq!(dup.launch_options.env_vars.get("FOO").map(String::as_str), Some("BAR"));
        assert!(dup.launch_options.linux_tools.mangohud);
        assert_eq!(std::fs::read(dup.game_dir.join("options.txt")).unwrap(), b"fov:100");
        assert_eq!(std::fs::read(dup.game_dir.join("saves/w1/level.dat")).unwrap(), b"world");
        assert!(!dup.game_dir.join("logs").exists());
        assert!(dup.game_dir.join("saves/cache/level.dat").is_file());
        assert!(!dup.game_dir.join("cache").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_launch_command_with_env_does_not_mutate_saved_env_vars() {
        let root = std::env::temp_dir().join(format!("sunrise-env-once-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let bin = root.join("bin/sunrise-client");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"exe").unwrap();
        let mut inst = Instance::new("Play", "Default", EngineId::new("sunrise"), &root);
        inst.launch_options.env_vars.insert("SAVED".into(), "yes".into());
        let build = GameBuild {
            id: "sunrise:v1".into(),
            engine: EngineId::new("sunrise"),
            version: "v1".into(),
            channel: BuildChannel::Stable,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(bin),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: None,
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
                builds: vec![build],
            },
            servers: ServerStore::default(),
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };

        let extra = vec![("ONCE".to_string(), "1".to_string())];
        let cmd = service
            .prepare_launch_command_with_env(&inst.id, None, &extra)
            .unwrap();
        assert_eq!(cmd.env.get("SAVED").map(String::as_str), Some("yes"));
        assert_eq!(cmd.env.get("ONCE").map(String::as_str), Some("1"));
        assert!(!service.instances.instances[0].launch_options.env_vars.contains_key("ONCE"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_server_rejects_unknown_engine() {
        let root = std::env::temp_dir().join(format!("sunrise-srv-unk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut service = LauncherService {
            location: DataLocation {
                root_dir: root.clone(),
            },
            engines: EngineRegistry::new(),
            mod_providers: vec![],
            settings: LauncherSettings::default(),
            profiles: ProfileStore {
                active_profile_id: None,
                profiles: vec![],
            },
            instances: InstanceStore {
                selected_instance_id: None,
                instances: vec![],
            },
            builds: BuildCatalog::default(),
            servers: ServerStore::default(),
            console: Arc::new(Mutex::new(LogBuffer::new())),
            active_game: None,
            active_servers: HashMap::new(),
        };
        let err = service
            .create_server("Bad", EngineId::new("bogus"))
            .unwrap_err();
        assert!(err.to_string().contains("Unknown engine"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn select_installed_server_build_prefers_newest_date_then_first_entry() {
        let root = std::env::temp_dir().join(format!("sunrise-srv-sel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let bin_a = root.join("a");
        let bin_b = root.join("b");
        std::fs::write(&bin_a, b"a").unwrap();
        std::fs::write(&bin_b, b"b").unwrap();

        let mk = |ver: &str, bin: PathBuf, ts: Option<chrono::DateTime<chrono::Utc>>| GameBuild {
            id: format!("horizon:{ver}"),
            engine: EngineId::new("horizon"),
            version: ver.into(),
            channel: BuildChannel::Nightly,
            installed: true,
            prepared: false,
            extras_enabled: false,
            binary_path: Some(bin),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: None,
            published_at: ts,
        };

        // When published_at is None (as in Horizon dist releases.json), first catalog entry wins.
        let untimestamped = vec![
            mk("newest", bin_a.clone(), None),
            mk("older", bin_b.clone(), None),
        ];
        assert_eq!(
            select_installed_server_build(
                &untimestamped,
                &EngineId::new("horizon"),
                BuildChannel::Nightly
            )
            .unwrap()
            .version,
            "newest"
        );

        // When published_at is present, greatest timestamp wins regardless of catalog order.
        let old_ts = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let new_ts = chrono::DateTime::parse_from_rfc3339("2026-12-20T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let timestamped = vec![
            mk("older", bin_b, Some(old_ts)),
            mk("newer", bin_a, Some(new_ts)),
        ];
        assert_eq!(
            select_installed_server_build(
                &timestamped,
                &EngineId::new("horizon"),
                BuildChannel::Nightly
            )
            .unwrap()
            .version,
            "newer"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
