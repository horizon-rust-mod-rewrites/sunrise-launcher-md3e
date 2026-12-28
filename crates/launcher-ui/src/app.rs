//! Root Material 3 Expressive shell (`NavigationRail` + `TopAppBar` + routed feature pages).

use crate::pages;
use crate::theme_bridge;
use gpui::{prelude::*, *};
use gpui_kit_material::icons::Symbol;
use gpui_kit_material::{prelude::*, theme};
use launcher_core::console::LogLevel;
use launcher_core::engine::EngineId;
use launcher_core::i18n::translate;
use launcher_core::mods::{ModEntry, ModKind};
use launcher_core::native_mods::{
    NativeBuildCancellation, NativeBuildOptions, NativeBuildOutcome, NativeBuildStep,
    NativeCheckReport, NativeModStatus,
};
use launcher_core::net::DownloadedBuild;
use launcher_core::settings::AppearanceMode;
use launcher_core::storage::StorageReport;
use launcher_core::worlds::WorldSummary;
use launcher_core::LauncherService;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Instances,
    Mods,
    Worlds,
    Servers,
    Skins,
    Console,
    Settings,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Instances => "instances",
            Self::Mods => "mods",
            Self::Worlds => "worlds",
            Self::Servers => "servers",
            Self::Skins => "skins",
            Self::Console => "console",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "instances" => Self::Instances,
            "mods" => Self::Mods,
            "worlds" => Self::Worlds,
            "servers" => Self::Servers,
            "skins" => Self::Skins,
            "console" => Self::Console,
            "settings" => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Play",
            Self::Instances => "Instances",
            Self::Mods => "Mods & Packs",
            Self::Worlds => "Worlds",
            Self::Servers => "Dedicated Servers",
            Self::Skins => "Local Skins",
            Self::Console => "Console & Logs",
            Self::Settings => "Settings",
        }
    }
}

pub struct LauncherApp {
    pub service: LauncherService,
    pub route: Route,
    pub rail_expanded: bool,
    pub engine_filter: Option<EngineId>,
    pub mods_tab: String,
    pub mods_page: usize,
    pub last_mods_query: String,
    pub live_modrinth_results: Vec<ModEntry>,
    pub cached_registry_by_engine: std::collections::HashMap<String, Vec<ModEntry>>,
    pub is_fetching_registry: bool,
    pub mod_icon_paths: std::collections::HashMap<String, Option<std::path::PathBuf>>,
    pub mod_icons_in_flight: std::collections::HashSet<String>,
    pub main_scroll_handle: ScrollHandle,
    pub server_tab: String,
    pub selected_server_idx: usize,
    pub is_downloading: bool,
    pub is_refreshing_releases: bool,
    pub is_building_native: bool,
    pub is_checking_native: bool,
    pub native_build_step: Option<String>,
    pub native_build_cancel: Option<NativeBuildCancellation>,
    pub cached_native_status: NativeModStatus,
    pub last_native_check: Option<NativeCheckReport>,
    pub is_searching_modrinth: bool,
    pub is_uploading_log: bool,
    pub is_preparing: bool,
    pub is_installing_mod: bool,
    pub is_importing_local_mods: bool,
    pub importing_local_mods_instance_id: Option<String>,
    pub mod_mutation_generation: u64,
    pub external_drag_count: Option<usize>,
    pub is_duplicating_instance: bool,
    pub is_checking_launcher_update: bool,
    pub is_updating_launcher: bool,
    pub available_launcher_update: Option<launcher_core::self_update::LauncherUpdateInfo>,
    pub launcher_update_status: Option<String>,
    pub theme_animating: bool,
    pub game_monitor_active: bool,
    pub cached_installed_mods: Vec<ModEntry>,
    pub cached_worlds: Vec<WorldSummary>,
    pub cached_screenshots: Vec<launcher_core::screenshots::ScreenshotEntry>,
    pub detected_mc_installs: Vec<launcher_core::mc_install::DetectedMinecraftInstall>,
    pub cached_storage_report: StorageReport,
    pub status_banner: Option<String>,
    pub mods_search_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub local_mod_path_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub profile_name_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub skin_path_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub instance_name_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub mc_dir_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub github_token_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub build_path_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub relocate_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub server_motd_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub server_port_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub global_env_input: gpui::Entity<gpui_kit::base::input::InputState>,
    pub instance_env_input: gpui::Entity<gpui_kit::base::input::InputState>,
}

impl LauncherApp {
    pub fn new(service: LauncherService, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cached_installed_mods = service
            .selected_instance()
            .map(|inst| service.installed_all_mods(inst))
            .unwrap_or_default();
        let cached_native_status = service
            .selected_instance()
            .and_then(|inst| service.native_mod_status(&inst.id).ok())
            .unwrap_or_default();
        let cached_worlds = service.worlds_for_selected();
        let cached_screenshots = service.screenshots_for_selected();
        let detected_mc_installs = service.detect_minecraft_installations();
        let cached_storage_report = service.storage_report();

        let mods_search_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let local_mod_path_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let profile_name_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let skin_path_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let instance_name_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let mc_dir_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let github_token_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let build_path_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let relocate_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let server_motd_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let server_port_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let global_env_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));
        let instance_env_input = cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx));

        Self {
            service,
            route: Route::Home,
            rail_expanded: true,
            engine_filter: None,
            mods_tab: "discover".into(),
            mods_page: 0,
            last_mods_query: String::new(),
            live_modrinth_results: Vec::new(),
            cached_registry_by_engine: std::collections::HashMap::new(),
            is_fetching_registry: false,
            mod_icon_paths: std::collections::HashMap::new(),
            mod_icons_in_flight: std::collections::HashSet::new(),
            main_scroll_handle: ScrollHandle::new(),
            server_tab: "overview".into(),
            selected_server_idx: 0,
            is_downloading: false,
            is_refreshing_releases: false,
            is_building_native: false,
            is_checking_native: false,
            native_build_step: None,
            native_build_cancel: None,
            cached_native_status,
            last_native_check: None,
            is_searching_modrinth: false,
            is_uploading_log: false,
            is_preparing: false,
            is_installing_mod: false,
            is_importing_local_mods: false,
            importing_local_mods_instance_id: None,
            mod_mutation_generation: 0,
            external_drag_count: None,
            is_duplicating_instance: false,
            is_checking_launcher_update: false,
            is_updating_launcher: false,
            available_launcher_update: None,
            launcher_update_status: None,
            theme_animating: false,
            game_monitor_active: false,
            cached_installed_mods,
            cached_worlds,
            cached_screenshots,
            detected_mc_installs,
            cached_storage_report,
            status_banner: None,
            mods_search_input,
            local_mod_path_input,
            profile_name_input,
            skin_path_input,
            instance_name_input,
            mc_dir_input,
            github_token_input,
            build_path_input,
            relocate_input,
            server_motd_input,
            server_port_input,
            global_env_input,
            instance_env_input,
        }
    }

    pub fn tr<'a>(&self, key: &'a str) -> &'a str {
        translate(&self.service.settings.language, key)
    }

    pub fn refresh_native_status_cache(&mut self) {
        self.cached_native_status = self
            .service
            .selected_instance()
            .and_then(|inst| self.service.native_mod_status(&inst.id).ok())
            .unwrap_or_default();
    }

    pub fn refresh_installed_mods_cache(&mut self) {
        self.cached_installed_mods = self
            .service
            .selected_instance()
            .map(|inst| self.service.installed_all_mods(inst))
            .unwrap_or_default();
        self.refresh_native_status_cache();
    }

    pub fn refresh_worlds_cache(&mut self) {
        self.cached_worlds = self.service.worlds_for_selected();
        self.cached_screenshots = self.service.screenshots_for_selected();
    }

    pub fn refresh_mc_installs_cache(&mut self) {
        self.detected_mc_installs = self.service.detect_minecraft_installations();
    }

    pub fn refresh_storage_cache(&mut self) {
        self.cached_storage_report = self.service.storage_report();
    }

    pub fn refresh_caches_for_route(&mut self) {
        match self.route {
            Route::Home => {
                self.refresh_mc_installs_cache();
                self.refresh_native_status_cache();
            }
            Route::Mods => self.refresh_installed_mods_cache(),
            Route::Worlds => self.refresh_worlds_cache(),
            Route::Settings => {
                self.refresh_storage_cache();
                self.refresh_mc_installs_cache();
            }
            _ => {}
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        self.service.log(LogLevel::Info, "ui", msg.clone());
        self.status_banner = Some(msg);
        cx.notify();
    }

    fn maybe_close_after_launch(&mut self, cx: &mut Context<Self>) {
        if !self.service.settings.close_launcher_on_play {
            return;
        }
        if !self.service.active_servers.is_empty() {
            self.set_status(
                "Game started (keeping launcher open while dedicated server(s) are running).",
                cx,
            );
            return;
        }
        let _ = self.service.save_all();
        cx.quit();
    }

    /// Launches an instance whose base build is already installed, triggering a non-blocking
    /// background native mod build first if enabled native mods require compilation.
    pub fn launch_ready_instance(
        &mut self,
        instance_id: String,
        world_to_join: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.service.native_mod_status(&instance_id),
            Ok(NativeModStatus::NeedsBuild { .. })
        ) {
            self.start_background_native_build(instance_id, true, world_to_join, cx);
            return;
        }
        match self.service.launch_instance_with_options(
            &instance_id,
            world_to_join.as_deref(),
            false,
        ) {
            Ok(()) => {
                self.start_game_monitor(cx);
                self.set_status(
                    "Game process started! Live output is streaming to Console.",
                    cx,
                );
                self.maybe_close_after_launch(cx);
            }
            Err(err) => self.set_status(format!("Launch error: {err}"), cx),
        }
    }

    /// Fetches live release metadata for an engine on a background OS thread without blocking the UI.
    pub fn start_background_refresh_releases(
        &mut self,
        engine_id: EngineId,
        cx: &mut Context<Self>,
    ) {
        if self.is_refreshing_releases {
            self.set_status("Release refresh is already in progress...", cx);
            return;
        }
        let Some(adapter) = self.service.engines.get(&engine_id) else {
            self.set_status(format!("Engine '{}' is not registered.", engine_id), cx);
            return;
        };
        let repo_url = adapter.repository_url().to_string();
        self.is_refreshing_releases = true;
        self.set_status(format!("Refreshing releases for {engine_id}..."), cx);

        let engine_for_thread = engine_id.clone();
        let (tx, rx) =
            std::sync::mpsc::channel::<Result<Vec<launcher_core::builds::GameBuild>, String>>();
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<Vec<launcher_core::builds::GameBuild>> {
                launcher_core::security::verify_safe_url(&repo_url)?;
                launcher_core::net::fetch_engine_releases(&repo_url, &engine_for_thread)
            })()
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_refreshing_releases = false;
                            match result {
                                Ok(fetched) => {
                                    let count = fetched.len();
                                    app.service.builds.upsert_builds(fetched);
                                    let _ = app.service.save_all();
                                    app.refresh_native_status_cache();
                                    app.set_status(
                                        format!("Refreshed {count} release(s) for {engine_id}."),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    app.set_status(format!("Refresh failed: {err}"), cx);
                                }
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_refreshing_releases = false;
                            app.set_status("Release refresh worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Runs GitHub Release download, SHA-256 verification, and archive extraction on a background
    /// OS thread so GPUI's UI event loop never blocks or crashes on Windows/Linux/macOS.
    pub fn start_background_download(
        &mut self,
        instance_id: String,
        launch_after: bool,
        world_to_join: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.is_downloading || self.is_building_native {
            self.set_status("A build or download is already in progress...", cx);
            return;
        }
        let Some(instance) = self
            .service
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
        else {
            self.set_status("No instance selected.", cx);
            return;
        };

        // If already installed on disk and launch_after is true, launch (or build native mods first)!
        if launch_after
            && let Some(existing) = self.service.resolve_build_for_instance(&instance)
            && existing.binary_path.as_ref().is_some_and(|p| p.exists())
        {
            self.launch_ready_instance(instance_id, world_to_join, cx);
            return;
        }

        let Some(adapter) = self.service.engines.get(&instance.engine) else {
            self.set_status(format!("Engine '{}' is not registered.", instance.engine), cx);
            return;
        };
        let repo_url = adapter.repository_url().to_string();
        let engine_id = instance.engine.clone();
        let channel = instance.channel;
        let pinned_version = instance.pinned_version.clone();
        let data_root = self.service.data_root();

        self.is_downloading = true;
        self.set_status(
            format!("Downloading & SHA-256 verifying {} build in background...", engine_id),
            cx,
        );

        let (tx, rx) = std::sync::mpsc::channel::<Result<DownloadedBuild, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::net::download_engine_build(
                &repo_url,
                &engine_id,
                channel,
                pinned_version.as_deref(),
                &data_root,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        let engine_done = instance.engine.clone();
        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_downloading = false;
                            match result {
                                Ok(dl) => {
                                    let short_sha = &dl.sha256[..12.min(dl.sha256.len())];
                                    let build_id = format!("{}:{}", engine_done.as_str(), dl.version);
                                    app.service.builds.upsert_builds(vec![
                                        launcher_core::builds::GameBuild {
                                            id: build_id.clone(),
                                            engine: engine_done.clone(),
                                            version: dl.version.clone(),
                                            channel: dl.channel,
                                            installed: true,
                                            prepared: false,
                                            resources_dir: None,
                                            extras_enabled: engine_done.as_str() == "sunrise",
                                            binary_path: Some(dl.binary_path.clone()),
                                            download_url: Some(dl.download_url.clone()),
                                            sha256: Some(dl.sha256.clone()),
                                            commit: dl.commit.clone(),
                                            published_at: dl.published_at,
                                        },
                                    ]);
                                    if let Some(inst_mut) = app
                                        .service
                                        .instances
                                        .instances
                                        .iter_mut()
                                        .find(|i| i.id == instance_id)
                                    {
                                        inst_mut.pinned_version = Some(dl.version.clone());
                                    }
                                    let _ = app.service.save_all();
                                    app.refresh_storage_cache();
                                    app.refresh_native_status_cache();

                                    if launch_after {
                                        app.launch_ready_instance(
                                            instance_id.clone(),
                                            world_to_join.clone(),
                                            cx,
                                        );
                                    } else {
                                        app.set_status(
                                            format!(
                                                "Installed {} (SHA-256 verified: {short_sha}…) -> {}",
                                                dl.version,
                                                dl.binary_path.display()
                                            ),
                                            cx,
                                        );
                                    }
                                }
                                Err(err) => app.set_status(format!("Download failed: {err}"), cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_downloading = false;
                            app.set_status("Download worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub fn start_background_instance_duplicate(
        &mut self,
        instance_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_duplicating_instance || self.is_importing_local_mods {
            self.set_status(
                "An instance duplication or mod import is already in progress...",
                cx,
            );
            return;
        }
        let (src_name, src_dir, dup) = match self.service.prepare_instance_duplicate(&instance_id) {
            Ok(prepared) => prepared,
            Err(e) => {
                self.set_status(format!("Duplicate failed: {e}"), cx);
                return;
            }
        };
        let dst_dir = dup.game_dir.clone();
        let dst_dir_worker = dst_dir.clone();
        self.is_duplicating_instance = true;
        self.set_status(format!("Duplicating '{}' in background...", src_name), cx);

        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            let res = LauncherService::copy_instance_files(&src_dir, &dst_dir_worker)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let mut pending_dup = Some(dup);
        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(copy_res) => {
                        let dup = pending_dup.take();
                        let _ = this.update(cx, |app, cx| {
                            app.is_duplicating_instance = false;
                            match (copy_res, dup) {
                                (Ok(()), Some(dup)) => match app.service.commit_duplicated_instance(&src_name, dup) {
                                    Ok(committed) => {
                                        app.mods_page = 0;
                                        app.live_modrinth_results.clear();
                                        app.last_native_check = None;
                                        app.refresh_worlds_cache();
                                        app.refresh_installed_mods_cache();
                                        app.refresh_storage_cache();
                                        app.set_status(
                                            format!("Duplicated instance as '{}'.", committed.name),
                                            cx,
                                        );
                                    }
                                    Err(e) => {
                                        let _ = std::fs::remove_dir_all(&dst_dir);
                                        app.set_status(format!("Duplicate failed: {e}"), cx);
                                    }
                                },
                                (Err(e), _) => app.set_status(format!("Duplicate failed: {e}"), cx),
                                (Ok(()), None) => app.set_status("Duplicate failed: missing staged metadata.", cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_duplicating_instance = false;
                            let _ = std::fs::remove_dir_all(&dst_dir);
                            app.set_status("Instance duplication worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub fn start_background_native_build(
        &mut self,
        instance_id: String,
        launch_after: bool,
        world_to_join: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.is_building_native || self.is_downloading || self.is_importing_local_mods {
            self.set_status("A build, download, or mod import is already in progress...", cx);
            return;
        }
        let Some(instance) = self
            .service
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
        else {
            self.set_status("No instance selected.", cx);
            return;
        };
        let Some(base_build) = self.service.resolve_build_for_instance(&instance) else {
            self.set_status(
                format!("No build available for {}. Download or import a build first.", instance.engine),
                cx,
            );
            return;
        };
        if !base_build.binary_path.as_ref().is_some_and(|p| p.exists()) {
            self.set_status(
                "Download or import a base engine build first before building native mods.",
                cx,
            );
            return;
        }

        enum NativeBuildMsg {
            Step(NativeBuildStep),
            Done(Result<NativeBuildOutcome, String>),
        }

        let cancel = NativeBuildCancellation::new();
        self.is_building_native = true;
        self.native_build_step = Some("Starting native mod build...".into());
        self.native_build_cancel = Some(cancel.clone());
        self.set_status("Compiling native Rust mods in background...", cx);

        let data_root = self.service.data_root();
        let console = std::sync::Arc::clone(&self.service.console);
        let (tx, rx) = std::sync::mpsc::channel::<NativeBuildMsg>();
        std::thread::spawn(move || {
            let outcome = launcher_core::native_mods::build_instance_native_mods(
                &data_root,
                &instance,
                &base_build,
                &NativeBuildOptions::default(),
                &cancel,
                &|step| {
                    let _ = tx.send(NativeBuildMsg::Step(step));
                },
                &console,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(NativeBuildMsg::Done(outcome));
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut steps = Vec::new();
                let mut done: Option<Result<NativeBuildOutcome, String>> = None;
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(NativeBuildMsg::Step(step)) => steps.push(step.display_text()),
                        Ok(NativeBuildMsg::Done(res)) => {
                            done = Some(res);
                            break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                let has_done = done.is_some();
                if !steps.is_empty() || has_done || disconnected {
                    let _ = this.update(cx, |app, cx| {
                        if let Some(last_step) = steps.last() {
                            app.native_build_step = Some(last_step.clone());
                        }
                        if let Some(result) = done {
                            app.is_building_native = false;
                            app.native_build_cancel = None;
                            app.native_build_step = None;
                            app.refresh_native_status_cache();
                            app.refresh_storage_cache();
                            match result {
                                Ok(outcome) => {
                                    let skipped_detail = if outcome.left_out.is_empty() {
                                        String::new()
                                    } else {
                                        let summary: Vec<String> = outcome
                                            .left_out
                                            .iter()
                                            .map(|m| format!("{} ({})", m.id, m.reason))
                                            .collect();
                                        format!(
                                            " — skipped {} incompatible: {}",
                                            outcome.left_out.len(),
                                            summary.join("; ")
                                        )
                                    };
                                    let verb = if outcome.reused { "Reused" } else { "Built" };
                                    if launch_after {
                                        match app.service.launch_instance_with_options(
                                            &instance_id,
                                            world_to_join.as_deref(),
                                            false,
                                        ) {
                                            Ok(()) => {
                                                app.start_game_monitor(cx);
                                                app.set_status(
                                                    format!(
                                                        "{verb} {} native mod(s) ({}) & launched{skipped_detail}",
                                                        outcome.built_mods.len(),
                                                        outcome.build_key,
                                                    ),
                                                    cx,
                                                );
                                                app.maybe_close_after_launch(cx);
                                            }
                                            Err(err) => {
                                                app.set_status(format!("Launch error: {err}"), cx)
                                            }
                                        }
                                    } else {
                                        app.set_status(
                                            format!(
                                                "{verb} native build {} ({} mod(s)){skipped_detail}",
                                                outcome.build_key,
                                                outcome.built_mods.len(),
                                            ),
                                            cx,
                                        );
                                    }
                                }
                                Err(err) => {
                                    app.set_status(format!("Native build failed: {err}"), cx)
                                }
                            }
                        } else if disconnected {
                            app.is_building_native = false;
                            app.native_build_cancel = None;
                            app.native_build_step = None;
                            app.set_status("Native build worker exited unexpectedly.", cx);
                        } else {
                            cx.notify();
                        }
                    });
                }
                if has_done || disconnected {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    pub fn cancel_native_build(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.native_build_cancel {
            cancel.stop();
            self.native_build_step = Some("Cancelling native mod build...".into());
            self.set_status("Stopping native mod build...", cx);
        }
    }

    pub fn is_mod_mutation_busy(&self) -> bool {
        self.is_importing_local_mods
            || self.is_installing_mod
            || self.is_building_native
            || self.is_checking_native
    }

    pub fn bump_mod_mutation_generation(&mut self) {
        self.mod_mutation_generation = self.mod_mutation_generation.wrapping_add(1);
        self.last_native_check = None;
    }

    pub fn is_instance_busy_for_delete(&self, instance_id: &str) -> bool {
        self.importing_local_mods_instance_id.as_deref() == Some(instance_id)
            || self.is_importing_local_mods
            || self.is_installing_mod
            || self.is_building_native
            || self.is_checking_native
            || self.is_duplicating_instance
    }

    pub fn start_background_native_check(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.is_mod_mutation_busy() {
            self.set_status(
                "A native check, build, or mod operation is already in progress...",
                cx,
            );
            return;
        }
        let Some(instance) = self
            .service
            .instances
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .cloned()
        else {
            self.set_status("No instance selected.", cx);
            return;
        };
        let Some(base_build) = self.service.resolve_build_for_instance(&instance) else {
            self.set_status(
                format!("No build available for {}.", instance.engine),
                cx,
            );
            return;
        };

        let check_gen = self.mod_mutation_generation;
        let check_inst_id = instance_id.clone();
        self.is_checking_native = true;
        self.set_status("Checking native mod compatibility in background...", cx);

        let data_root = self.service.data_root();
        let console = std::sync::Arc::clone(&self.service.console);
        let cancel = NativeBuildCancellation::new();
        let (tx, rx) = std::sync::mpsc::channel::<Result<NativeCheckReport, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::native_mods::check_instance_native_mods(
                &data_root,
                &instance,
                &base_build,
                &cancel,
                &console,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_checking_native = false;
                            match result {
                                Ok(report) => {
                                    let is_fresh = app.mod_mutation_generation == check_gen
                                        && app
                                            .service
                                            .selected_instance()
                                            .is_some_and(|i| i.id == check_inst_id);
                                    if !is_fresh {
                                        app.set_status(
                                            "Discarded stale native compatibility check after mods or instance changed.",
                                            cx,
                                        );
                                        return;
                                    }
                                    let usable = report
                                        .mods
                                        .iter()
                                        .filter(|m| {
                                            matches!(
                                                m.status,
                                                launcher_core::native_mods::ModCheckVerdict::MadeFor
                                                    | launcher_core::native_mods::ModCheckVerdict::Fits { .. }
                                            )
                                        })
                                        .count();
                                    let bad = report.mods.len().saturating_sub(usable);
                                    let base_ver = report.base_version.clone();
                                    app.last_native_check = Some(report);
                                    app.set_status(
                                        format!(
                                            "Native check for {base_ver}: {usable} compatible, {bad} incompatible/refused."
                                        ),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    app.set_status(format!("Compatibility check failed: {err}"), cx);
                                }
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_checking_native = false;
                            app.set_status("Compatibility check worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Runs live Modrinth search on a background OS thread without blocking the UI loop.
    pub fn start_background_modrinth_search(
        &mut self,
        kind: ModKind,
        engine: EngineId,
        cx: &mut Context<Self>,
    ) {
        if self.is_searching_modrinth {
            return;
        }
        let query = self.mods_search_input.read(cx).value().to_string();
        self.is_searching_modrinth = true;
        self.set_status("Searching Modrinth over verified HTTPS...", cx);

        let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<ModEntry>, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::net::search_modrinth_packs(&query, kind, &engine)
                .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_searching_modrinth = false;
                            match result {
                                Ok(results) => {
                                    let n = results.len();
                                    app.live_modrinth_results = results;
                                    app.mods_page = 0;
                                    app.set_status(
                                        format!("Loaded {n} live pack(s) from Modrinth over verified HTTPS."),
                                        cx,
                                    );
                                }
                                Err(err) => app.set_status(format!("Modrinth search failed: {err}"), cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_searching_modrinth = false;
                            app.set_status("Modrinth search worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Fetches live mod registry entries for the active engine (Sunrise or Horizon) on a background OS thread.
    pub fn start_background_sunrise_registry(
        &mut self,
        engine: EngineId,
        force_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_fetching_registry {
            return;
        }
        let engine_key = engine.as_str().to_string();
        let engine_label = if engine_key == "horizon" {
            "Horizon"
        } else {
            "Sunrise"
        };
        self.is_fetching_registry = true;
        self.set_status(format!("Fetching live {engine_label} Mod Registry..."), cx);

        let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<ModEntry>, String>>();
        std::thread::spawn(move || {
            let outcome = if force_refresh {
                launcher_core::net::fetch_engine_mod_registry_fresh(&engine)
            } else {
                launcher_core::net::fetch_engine_mod_registry(&engine)
            }
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_fetching_registry = false;
                            match result {
                                Ok(results) => {
                                    let n = results.len();
                                    app.cached_registry_by_engine
                                        .insert(engine_key.clone(), results);
                                    app.mods_page = 0;
                                    app.set_status(
                                        format!("Loaded {n} mod(s) from {engine_label} Registry."),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    app.set_status(format!("{engine_label} registry fetch failed: {err}"), cx);
                                }
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_fetching_registry = false;
                            app.set_status("Registry fetch worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Triggers a non-blocking background fetch for the selected instance's engine registry if not cached yet.
    pub fn ensure_registry_loaded_for_selected(&mut self, cx: &mut Context<Self>) {
        let engine = self
            .service
            .selected_instance()
            .map(|i| i.engine.clone())
            .unwrap_or_else(|| EngineId::new("sunrise"));
        if !self.cached_registry_by_engine.contains_key(engine.as_str())
            && !self.is_fetching_registry
        {
            self.start_background_sunrise_registry(engine, false, cx);
        }
    }

    /// Fetches missing mod/pack favicons asynchronously on background OS threads without blocking render.
    /// Does NOT call `cx.notify()` synchronously when queuing, preventing render loops.
    pub fn request_mod_icons(&mut self, urls: Vec<String>, cx: &mut Context<Self>) {
        let mut pending = Vec::new();
        for url in urls {
            if url.trim().is_empty()
                || self.mod_icon_paths.contains_key(&url)
                || self.mod_icons_in_flight.contains(&url)
                || pending.contains(&url)
            {
                continue;
            }
            self.mod_icons_in_flight.insert(url.clone());
            pending.push(url);
        }
        if pending.is_empty() {
            return;
        }

        let data_root = self.service.data_root();
        let (tx, rx) = std::sync::mpsc::channel::<(String, Option<std::path::PathBuf>)>();
        std::thread::spawn(move || {
            let worker_count = pending.len().clamp(1, 4);
            let chunk_size = pending.len().div_ceil(worker_count);
            std::thread::scope(|scope| {
                for chunk in pending.chunks(chunk_size) {
                    let tx = tx.clone();
                    let data_root = &data_root;
                    scope.spawn(move || {
                        for url in chunk {
                            let path_opt =
                                launcher_core::net::fetch_cached_mod_icon(url, data_root).ok();
                            let _ = tx.send((url.clone(), path_opt));
                        }
                    });
                }
            });
            drop(tx);
        });

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
                let mut batch = Vec::new();
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(item) => batch.push(item),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if !batch.is_empty() {
                    let _ = this.update(cx, |app, cx| {
                        for (url, path_opt) in batch {
                            app.mod_icons_in_flight.remove(&url);
                            app.mod_icon_paths.insert(url, path_opt);
                        }
                        cx.notify();
                    });
                }
                if disconnected {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn scroll_main_to_top(&self) {
        self.main_scroll_handle.set_offset(point(px(0.0), px(0.0)));
    }

    /// Downloads and installs a mod or pack into the selected instance on a background thread.
    pub fn start_background_mod_install(&mut self, entry: ModEntry, cx: &mut Context<Self>) {
        if self.is_mod_mutation_busy() {
            self.set_status("A mod or native operation is already in progress...", cx);
            return;
        }
        let Some(instance) = self.service.selected_instance().cloned() else {
            self.set_status("No instance selected.", cx);
            return;
        };
        self.is_installing_mod = true;
        let mod_name = entry.name.clone();
        self.set_status(format!("Installing '{mod_name}'..."), cx);

        let (tx, rx) = std::sync::mpsc::channel::<Result<ModEntry, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::net::install_mod_entry(
                &entry,
                &instance.game_dir,
                &instance.engine,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_installing_mod = false;
                            match result {
                                Ok(installed) => {
                                    app.bump_mod_mutation_generation();
                                    app.refresh_installed_mods_cache();
                                    app.refresh_storage_cache();
                                    app.set_status(
                                        format!("Installed '{}'!", installed.name),
                                        cx,
                                    );
                                }
                                Err(err) => app.set_status(format!("Install failed: {err}"), cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_installing_mod = false;
                            app.set_status("Mod install worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub fn preferred_drop_mod_kind(&self) -> Option<ModKind> {
        match self.mods_tab.as_str() {
            "resourcepacks" => Some(ModKind::ResourcePack),
            "shaderpacks" => Some(ModKind::ShaderPack),
            "datapacks" => Some(ModKind::DataPack),
            _ => None,
        }
    }

    /// Imports one or more local mod/pack files or folders on a background OS thread without blocking the UI.
    pub fn start_background_local_mod_import(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        if self.is_mod_mutation_busy() {
            self.set_status("A mod or native operation is already in progress...", cx);
            return;
        }
        let Some(instance) = self.service.selected_instance().cloned() else {
            self.set_status("No instance selected.", cx);
            return;
        };
        let preferred_kind = self.preferred_drop_mod_kind();
        let count = paths.len();
        self.is_importing_local_mods = true;
        self.importing_local_mods_instance_id = Some(instance.id.clone());
        self.set_status(
            if count == 1 {
                "Importing 1 item...".to_string()
            } else {
                format!("Importing {count} items...")
            },
            cx,
        );

        let (tx, rx) = std::sync::mpsc::channel::<launcher_core::mods::BatchModImportReport>();
        std::thread::spawn(move || {
            let report = launcher_core::mods::import_local_mods(
                &paths,
                &instance.game_dir,
                &instance.engine,
                preferred_kind,
            );
            let _ = tx.send(report);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(report) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_importing_local_mods = false;
                            app.importing_local_mods_instance_id = None;
                            for entry in &report.imported {
                                app.service.log(
                                    LogLevel::Info,
                                    "mods",
                                    format!(
                                        "Imported {} '{}' ({})",
                                        entry.kind.label(),
                                        entry.name,
                                        entry.id
                                    ),
                                );
                            }
                            for (path, err) in &report.failed {
                                app.service.log(
                                    LogLevel::Warn,
                                    "mods",
                                    format!("Failed to import '{}': {err}", path.display()),
                                );
                            }
                            if !report.imported.is_empty() {
                                app.bump_mod_mutation_generation();
                                app.refresh_installed_mods_cache();
                                app.refresh_storage_cache();
                                if app.mods_tab != "installed" {
                                    app.mods_tab = "installed".into();
                                    app.mods_page = 0;
                                    app.live_modrinth_results.clear();
                                }
                            }
                            app.set_status(report.summary_message(), cx);
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(80))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_importing_local_mods = false;
                            app.importing_local_mods_instance_id = None;
                            app.set_status("Local mod import worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Opens a native OS file or folder picker for importing local mods/packs into the selected instance.
    pub fn open_mod_file_picker(&mut self, directories: bool, cx: &mut Context<Self>) {
        if self.is_mod_mutation_busy() {
            self.set_status("A mod or native operation is already in progress...", cx);
            return;
        }
        if self.service.selected_instance().is_none() {
            self.set_status("No instance selected.", cx);
            return;
        }
        let prompt_label = if directories {
            "Import Mod or Pack Folder(s)"
        } else {
            "Import Mod or Pack File(s)"
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: Some(prompt_label.into()),
        });
        cx.spawn(async move |this, cx| {
            match rx.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    let _ = this.update(cx, |app, cx| {
                        app.start_background_local_mod_import(paths, cx);
                    });
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    let _ = this.update(cx, |app, cx| {
                        app.set_status(format!("File picker failed: {err}"), cx);
                    });
                }
                Err(_) => {}
            }
        })
        .detach();
    }

    /// Runs `sunrise-prepare` against a real Minecraft installation on a background OS thread.
    pub fn start_background_prepare(
        &mut self,
        minecraft_dir: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.is_preparing {
            self.set_status("Resource preparation is already in progress...", cx);
            return;
        }
        let Some(instance) = self.service.selected_instance().cloned() else {
            self.set_status("No instance selected.", cx);
            return;
        };
        let Some(build) = self.service.resolve_build_for_instance(&instance) else {
            self.set_status(
                format!("No build installed for {}. Download or import one first.", instance.engine),
                cx,
            );
            return;
        };
        let Some(client_binary) = build.binary_path.clone() else {
            self.set_status("Selected build has no client binary on disk.", cx);
            return;
        };

        self.is_preparing = true;
        self.set_status("Preparing engine resources from Minecraft installation...", cx);

        let mc_dir = minecraft_dir.or_else(|| self.service.settings.minecraft_install_dir.clone());
        let data_root = self.service.data_root();
        let console = std::sync::Arc::clone(&self.service.console);
        let engine = build.engine.clone();
        let version = build.version.clone();

        let (tx, rx) = std::sync::mpsc::channel::<Result<std::path::PathBuf, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::mc_install::prepare_engine_resources(
                &client_binary,
                &engine,
                &version,
                mc_dir.as_deref(),
                None,
                None,
                &data_root,
                console,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        let build_engine = build.engine.clone();
        let build_version = build.version.clone();
        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_preparing = false;
                            match result {
                                Ok(out_dir) => {
                                    if let Some(b) = app
                                        .service
                                        .builds
                                        .builds
                                        .iter_mut()
                                        .find(|b| b.engine == build_engine && b.version == build_version)
                                    {
                                        b.prepared = true;
                                        b.resources_dir = Some(out_dir.clone());
                                    }
                                    let _ = app.service.save_all();
                                    app.refresh_storage_cache();
                                    app.set_status(
                                        format!("Prepared resources at {}", out_dir.display()),
                                        cx,
                                    );
                                }
                                Err(err) => app.set_status(format!("Prepare failed: {err}"), cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(120))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_preparing = false;
                            app.set_status("Prepare worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Checks GitHub Releases for a newer launcher build without installing or restarting.
    pub fn start_background_check_launcher_update(&mut self, cx: &mut Context<Self>) {
        if self.is_checking_launcher_update || self.is_updating_launcher {
            self.set_status("Launcher update check/install is already in progress...", cx);
            return;
        }
        self.is_checking_launcher_update = true;
        self.launcher_update_status = Some("Checking GitHub Releases...".into());
        self.set_status("Checking GitHub Releases for launcher update...", cx);

        let token = self.service.settings.github_token.clone();
        let (tx, rx) = std::sync::mpsc::channel::<
            Result<launcher_core::self_update::LauncherUpdateInfo, String>,
        >();
        std::thread::spawn(move || {
            let outcome = launcher_core::self_update::check_launcher_update_with_token(
                token.as_deref(),
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_checking_launcher_update = false;
                            match result {
                                Ok(info) => {
                                    let summary = format!(
                                        "Update available: {} ({})",
                                        info.name, info.asset_name
                                    );
                                    app.launcher_update_status = Some(summary.clone());
                                    app.available_launcher_update = Some(info);
                                    app.set_status(summary, cx);
                                }
                                Err(err) => {
                                    app.available_launcher_update = None;
                                    app.launcher_update_status =
                                        Some(format!("Update check failed: {err}"));
                                    app.set_status(format!("Launcher update check failed: {err}"), cx);
                                }
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_checking_launcher_update = false;
                            app.launcher_update_status =
                                Some("Update check worker exited unexpectedly.".into());
                            app.set_status("Launcher update check worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Downloads, SHA-256 verifies, replaces the running executable in place, and restarts
    /// into the previously checked launcher update.
    pub fn start_background_install_launcher_update(&mut self, cx: &mut Context<Self>) {
        if self.is_updating_launcher || self.is_checking_launcher_update {
            self.set_status("Launcher update is already in progress...", cx);
            return;
        }
        let Some(info) = self.available_launcher_update.clone() else {
            self.set_status("Check for updates first before updating.", cx);
            return;
        };

        self.is_updating_launcher = true;
        self.launcher_update_status = Some(format!("Downloading {}...", info.asset_name));
        self.set_status(format!("Downloading launcher update {}...", info.name), cx);

        let data_root = self.service.data_root();
        let token = self.service.settings.github_token.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(String, std::path::PathBuf), String>>();
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<(String, std::path::PathBuf)> {
                let exe = launcher_core::self_update::download_and_install_update_with_token(
                    &info,
                    &data_root,
                    token.as_deref(),
                )?;
                Ok((info.tag, exe))
            })()
            .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_updating_launcher = false;
                            match result {
                                Ok((tag, exe)) => {
                                    app.launcher_update_status =
                                        Some(format!("Updated to {tag}! Restarting..."));
                                    app.set_status(
                                        format!("Updated launcher to {tag}! Restarting..."),
                                        cx,
                                    );
                                    if let Err(err) =
                                        launcher_core::self_update::restart_into_updated_exe(&exe)
                                    {
                                        app.set_status(
                                            format!("Updated to {tag}, please restart manually: {err}"),
                                            cx,
                                        );
                                    }
                                }
                                Err(err) => {
                                    app.launcher_update_status =
                                        Some(format!("Launcher update failed: {err}"));
                                    app.set_status(format!("Launcher update failed: {err}"), cx);
                                }
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_updating_launcher = false;
                            app.launcher_update_status =
                                Some("Launcher update worker exited unexpectedly.".into());
                            app.set_status("Launcher update worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Uploads scrubbed console logs to mclo.gs on a background OS thread.
    pub fn start_background_log_upload(&mut self, cx: &mut Context<Self>) {
        if self.is_uploading_log {
            return;
        }
        let scrubbed = match self.service.export_scrubbed_log() {
            Ok(s) => s,
            Err(err) => {
                self.set_status(format!("Upload failed: {err}"), cx);
                return;
            }
        };
        self.is_uploading_log = true;
        self.set_status("Uploading scrubbed log to mclo.gs...", cx);

        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            let outcome = launcher_core::net::upload_scrubbed_log_to_mclogs(&scrubbed)
                .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_uploading_log = false;
                            match result {
                                Ok(url) => {
                                    app.service.log(
                                        LogLevel::Info,
                                        "console",
                                        format!("Uploaded scrubbed log to verified URL: {url}"),
                                    );
                                    app.set_status(
                                        format!("Uploaded scrubbed log to verified link: {url}"),
                                        cx,
                                    );
                                }
                                Err(err) => app.set_status(format!("Upload failed: {err}"), cx),
                            }
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.is_uploading_log = false;
                            app.set_status("Log upload worker exited unexpectedly.", cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Polls running game & server processes every 250ms to stream console updates and record exits.
    pub fn start_game_monitor(&mut self, cx: &mut Context<Self>) {
        if self.game_monitor_active {
            return;
        }
        self.game_monitor_active = true;
        let mut last_line_count = self
            .service
            .console
            .lock()
            .map(|b| b.lines.len())
            .unwrap_or(0);

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;

                let mut keep_running = false;
                let updated = this.update(cx, |app, cx| {
                    let mut changed = app.service.refresh_server_statuses();
                    if let Some((_, code, elapsed)) = app.service.poll_active_game() {
                        app.refresh_worlds_cache();
                        app.refresh_storage_cache();
                        let msg = match code {
                            Some(0) => format!("Game exited cleanly after {elapsed}s."),
                            Some(2) => "Game refused launch flags (exit code 2). Check Console output.".into(),
                            Some(c) => format!("Game exited with code {c} after {elapsed}s. Check Console output."),
                            None => format!("Game terminated after {elapsed}s."),
                        };
                        app.status_banner = Some(msg);
                        changed = true;
                    }

                    let current_lines = app
                        .service
                        .console
                        .lock()
                        .map(|b| b.lines.len())
                        .unwrap_or(0);
                    if current_lines != last_line_count {
                        last_line_count = current_lines;
                        changed = true;
                    }

                    keep_running =
                        app.service.active_game.is_some() || !app.service.active_servers.is_empty();
                    if !keep_running {
                        app.game_monitor_active = false;
                    }
                    if changed {
                        cx.notify();
                    }
                });

                if updated.is_err() || !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn apply_current_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scheme = theme_bridge::scheme_from_settings(&self.service.settings.theme);
        let running = theme::advance_component_theme(scheme, 1.0, window, cx);
        if running && !self.theme_animating {
            self.theme_animating = true;
            cx.on_next_frame(window, |app, window, cx| {
                app.theme_animating = false;
                app.apply_current_theme(window, cx);
            });
        }
    }

    fn nav_icon(name: &str) -> NavIcon {
        let sym = Symbol::named(name)
            .or_else(|| Symbol::named("apps"))
            .expect("fallback symbol exists");
        NavIcon::symbol(sym)
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items = vec![
            NavItem::new("home", self.tr("Play"), Self::nav_icon("play_arrow")),
            NavItem::new("instances", self.tr("Instances"), Self::nav_icon("folder_open")),
            NavItem::new("mods", self.tr("Mods"), Self::nav_icon("extension")),
            NavItem::new("worlds", self.tr("Worlds"), Self::nav_icon("public")),
            NavItem::new("servers", self.tr("Servers"), Self::nav_icon("dns")),
            NavItem::new("skins", self.tr("Skins"), Self::nav_icon("checkroom")),
            NavItem::new("console", self.tr("Console"), Self::nav_icon("terminal")),
            NavItem::new("settings", self.tr("Settings"), Self::nav_icon("settings")),
        ];

        NavigationRail::new("launcher-rail", "Primary Navigation")
            .container(ColorRole::SURFACE_CONTAINER)
            .items(items)
            .selected(self.route.as_str())
            .expanded(self.rail_expanded)
            .on_change(cx.listener(|this, val: &SharedString, _, cx| {
                this.route = Route::from_str(val.as_ref());
                this.refresh_caches_for_route();
                if this.route == Route::Mods {
                    this.ensure_registry_loaded_for_selected(cx);
                }
                this.scroll_main_to_top();
                cx.notify();
            }))
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_profile = self
            .service
            .active_profile()
            .map(|p| format!("Offline: {}", p.username))
            .unwrap_or_else(|| "Offline: Player".into());

        let is_dark = self.service.settings.theme.mode == AppearanceMode::Dark;
        let mode_label = if is_dark { "Light" } else { "Dark" };

        let engine_subtitle = self
            .service
            .selected_instance()
            .map(|inst| format!("{} • Engine: {}", inst.name, inst.engine))
            .unwrap_or_else(|| "Sunrise & Horizon Rust Multi-Engine".into());

        TopAppBar::new("launcher-top-bar", TopAppBarVariant::Small)
            .title(self.tr(self.route.title()))
            .subtitle(engine_subtitle)
            .action(
                AssistChip::new("offline-profile-chip", active_profile).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.route = Route::Skins;
                        cx.notify();
                    },
                )),
            )
            .action(
                MaterialButton::new("toggle-theme-btn")
                    .variant(ButtonVariant::Tonal)
                    .button_size(ButtonSize::Small)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.service.settings.theme.mode = match this.service.settings.theme.mode {
                            AppearanceMode::Dark => AppearanceMode::Light,
                            AppearanceMode::Light => AppearanceMode::Dark,
                        };
                        let _ = this.service.save_all();
                        this.apply_current_theme(window, cx);
                        cx.notify();
                    }))
                    .child(mode_label),
            )
    }
}

impl Render for LauncherApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() || self.route != Route::Mods {
            self.external_drag_count = None;
        }
        if self.route == Route::Mods {
            let cur_q = self.mods_search_input.read(cx).value().to_string();
            if cur_q != self.last_mods_query {
                self.last_mods_query = cur_q;
                self.mods_page = 0;
            }
        }

        let is_mods_route = self.route == Route::Mods;
        let show_drop_overlay =
            is_mods_route && self.external_drag_count.is_some() && cx.has_active_drag();
        let drag_count = self.external_drag_count.unwrap_or(0);
        let preferred_kind = self.preferred_drop_mod_kind();
        let target_instance_label = self
            .service
            .selected_instance()
            .map(|inst| format!("{} ({})", inst.name, inst.engine))
            .unwrap_or_else(|| "selected instance".into());

        let page_content: AnyElement = match self.route {
            Route::Home => pages::home::render(self, cx).into_any_element(),
            Route::Instances => pages::instances::render(self, cx).into_any_element(),
            Route::Mods => pages::mods::render(self, cx).into_any_element(),
            Route::Worlds => pages::worlds::render(self, cx).into_any_element(),
            Route::Servers => pages::servers::render(self, cx).into_any_element(),
            Route::Skins => pages::skins::render(self, cx).into_any_element(),
            Route::Console => pages::console::render(self, cx).into_any_element(),
            Route::Settings => pages::settings::render(self, cx).into_any_element(),
        };

        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(color(ColorRole::SURFACE))
            .text_color(color(ColorRole::ON_SURFACE))
            .when(is_mods_route, |el| {
                el.on_drag_move::<ExternalPaths>(cx.listener(
                    |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                        let count = event.drag(cx).paths().len();
                        if count > 0 && this.external_drag_count != Some(count) {
                            this.external_drag_count = Some(count);
                            cx.notify();
                        }
                    },
                ))
                .on_drop::<ExternalPaths>(cx.listener(
                    |this, paths: &ExternalPaths, _, cx| {
                        this.external_drag_count = None;
                        if !paths.paths().is_empty() {
                            this.start_background_local_mod_import(paths.paths().to_vec(), cx);
                        }
                    },
                ))
            })
            .child(self.render_rail(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .child(self.render_top_bar(cx))
                    .when_some(self.status_banner.clone(), |el, msg| {
                        el.child(
                            div()
                                .px(rem(1.5))
                                .pt(rem(0.75))
                                .child(notice_banner("status-banner", NoticeKind::Info, msg)),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("main-scroll-pane")
                                    .track_scroll(&self.main_scroll_handle)
                                    .size_full()
                                    .p(rem(1.5))
                                    .overflow_y_scroll()
                                    .child(page_content),
                            )
                            .when(show_drop_overlay, |el| {
                                let mut scrim = color(ColorRole::SURFACE);
                                scrim.a = 0.92;
                                let headline = if drag_count == 1 {
                                    format!("Drop 1 item to install into {target_instance_label}")
                                } else {
                                    format!(
                                        "Drop {drag_count} items to install into {target_instance_label}"
                                    )
                                };
                                let hint = match preferred_kind {
                                    Some(kind) => format!(
                                        "Auto-detects .smod, .hmod, .hshader, pack .zip, and unpacked folders • Generic .zip files install as {}",
                                        kind.label()
                                    ),
                                    None => {
                                        "Auto-detects .smod, .hmod, .hshader, pack .zip, and unpacked mod/pack folders"
                                            .into()
                                    }
                                };
                                let upload_sym = Symbol::named("upload_file")
                                    .or_else(|| Symbol::named("apps"))
                                    .expect("fallback symbol exists");

                                el.child(
                                    div()
                                        .id("mods-drop-overlay-backdrop")
                                        .absolute()
                                        .inset_0()
                                        .p(px(24.0))
                                        .bg(scrim)
                                        .occlude()
                                        .on_drop::<ExternalPaths>(cx.listener(
                                            |this, paths: &ExternalPaths, _, cx| {
                                                this.external_drag_count = None;
                                                if !paths.paths().is_empty() {
                                                    this.start_background_local_mod_import(
                                                        paths.paths().to_vec(),
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .child(
                                            drop_target(
                                                "mods-drop-overlay",
                                                "Drop mods or packs to install",
                                                true,
                                            )
                                            .size_full()
                                            .p(px(32.0))
                                            .gap(px(12.0))
                                            .child(
                                                gpui_kit_material::icons::Icon::from(upload_sym)
                                                    .size(px(48.0))
                                                    .color(color(ColorRole::PRIMARY)),
                                            )
                                            .child(
                                                accessible_text("mods-drop-overlay-title", headline)
                                                    .text_size(TEXT_HEADLINE)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(color(ColorRole::ON_SURFACE)),
                                            )
                                            .child(
                                                accessible_text("mods-drop-overlay-hint", hint)
                                                    .whitespace_normal()
                                                    .text_size(TEXT_BODY)
                                                    .text_color(color(
                                                        ColorRole::ON_SURFACE_VARIANT,
                                                    )),
                                            ),
                                        ),
                                )
                            }),
                    ),
            )
    }
}
