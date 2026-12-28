//! Headless CLI sharing the exact same decoupled [`LauncherService`] as the GPUI MD3E app.

use anyhow::Result;
use clap::{Parser, Subcommand};
use engine_horizon::{HorizonEngine, HorizonModProvider};
use engine_sunrise::{SunriseEngine, SunriseModProvider};
use launcher_core::engine::{EngineId, EngineRegistry};
use launcher_core::instance::Instance;
use launcher_core::mods::ModKind;
use launcher_core::native_mods::{
    ModCheckVerdict, NativeBuildCancellation, NativeBuildOptions, NativeModStatus,
    build_server_native_mods,
};
use launcher_core::security::{
    open_safe_url_in_browser, sha256_file, verify_safe_url, verify_sha256, virustotal_file_url,
};
use launcher_core::shortcut::create_desktop_shortcut;
use launcher_core::storage::{StorageReport, format_bytes};
use launcher_core::worlds::{backup_world, copy_world, delete_world, list_worlds};
use launcher_core::LauncherService;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "sunrise-launcher-cli",
    about = "Decoupled Sunrise & Horizon Rust Launcher CLI (offline profiles, hashsum checks, VirusTotal links)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch or dry-run an instance
    Play {
        #[arg(long)]
        instance: Option<String>,
        #[arg(long)]
        world: Option<String>,
        /// Actually spawn the game binary instead of printing the command
        #[arg(long)]
        run: bool,
        /// Skip automatic native Rust mod compilation before launching
        #[arg(long)]
        no_build_native: bool,
        /// Extra environment variable(s) for this launch (e.g. 'RUST_LOG = "debug"' or '$env.RUST_BACKTRACE = "1"')
        #[arg(long = "env")]
        env: Vec<String>,
    },
    /// Manage global or per-instance launch environment variables
    Env {
        #[command(subcommand)]
        action: EnvAction,
    },
    /// Fetch live GitHub Releases for an engine over verified HTTPS
    RefreshReleases {
        #[arg(long, default_value = "sunrise")]
        engine: String,
    },
    /// Compute or verify the SHA-256 hashsum of a mod or build file
    VerifyHash {
        file: PathBuf,
        #[arg(long)]
        expected: Option<String>,
    },
    /// Build (and optionally open) a verified VirusTotal scan link for a local mod file
    Virustotal {
        file: PathBuf,
        #[arg(long)]
        open: bool,
    },
    /// Check whether a URL passes the launcher's strict HTTPS host allowlist
    VerifyUrl { url: String },
    /// Manage local offline player profiles
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Manage game instances (Sunrise or Horizon Rust)
    Instance {
        #[command(subcommand)]
        action: InstanceAction,
    },
    /// Discover or list mods and packs
    Mods {
        #[arg(long)]
        engine: Option<String>,
        #[arg(long, default_value = "")]
        query: String,
        #[arg(long)]
        live: bool,
        #[arg(long)]
        install: Option<String>,
        #[arg(long)]
        remove: Option<PathBuf>,
        #[arg(long)]
        toggle: Option<PathBuf>,
    },
    /// Compile, check compatibility, import, and manage native Rust mods
    Native {
        #[command(subcommand)]
        action: NativeAction,
    },
    /// Detect real Minecraft installations on this system
    DetectMc,
    /// Prepare Sunrise/Horizon engine resources from a real Minecraft installation
    Prepare {
        #[arg(long)]
        minecraft: Option<PathBuf>,
        #[arg(long)]
        server_jar: Option<PathBuf>,
    },
    /// Import worlds, packs, screenshots, and settings from a real Minecraft instance folder
    ImportMc {
        path: PathBuf,
    },
    /// Import a local engine build archive (.zip / .tar.gz) or binary
    ImportBuild {
        path: PathBuf,
        #[arg(long, default_value = "sunrise")]
        engine: String,
    },
    /// Manage screenshots in the selected instance
    Screenshots {
        #[command(subcommand)]
        action: ScreenshotAction,
    },
    /// Manage local Sunrise/Horizon servers
    Server {
        #[command(subcommand)]
        action: ServerAction,
    },
    /// Manage worlds in an instance
    Worlds {
        #[command(subcommand)]
        action: WorldAction,
    },
    /// Upload a scrubbed console log to mclo.gs
    ShareLog,
    /// Inspect or clear launcher storage
    Storage {
        #[arg(long)]
        clear_cache: bool,
    },
    /// Download the latest launcher release, replace this executable, and exit
    UpdateLauncher,
}

#[derive(Subcommand)]
enum NativeAction {
    /// Inspect native Rust mod compilation status for an instance
    Status {
        #[arg(long)]
        instance: Option<String>,
    },
    /// Run native-check compatibility verification without compiling
    Check {
        #[arg(long)]
        instance: Option<String>,
    },
    /// Compile enabled native Rust mods (client build, or headless server bundle via --server-out)
    Build {
        #[arg(long)]
        instance: Option<String>,
        /// Fail if any enabled mod is incompatible instead of skipping it
        #[arg(long)]
        strict: bool,
        /// Force compiling mixins from source instead of prebuilt binary blobs
        #[arg(long)]
        mixins_from_source: bool,
        /// Compile mods from an explicit directory instead of the instance's native mods folder
        #[arg(long)]
        mods_dir: Option<PathBuf>,
        /// Build and export a standalone native-modded dedicated server to this new directory
        #[arg(long)]
        server_out: Option<PathBuf>,
    },
    /// Validate and import a local .smod/.hmod archive or project folder into the selected instance
    Import { path: PathBuf },
    /// Clear native build staging/work dirs (or all native toolchains/SDKs with --all)
    ClearCache {
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum ScreenshotAction {
    List,
    Delete { name: String },
}

#[derive(Subcommand)]
enum ServerAction {
    List,
    Create {
        name: String,
        #[arg(long, default_value = "sunrise")]
        engine: String,
        #[arg(long, default_value_t = 25565)]
        port: u16,
    },
    Start { id: String },
    Stop { id: String },
    Backup { id: String },
}

#[derive(Subcommand)]
enum ProfileAction {
    List,
    Add { username: String },
    Select { name_or_id: String },
}

#[derive(Subcommand)]
enum InstanceAction {
    List,
    Create {
        name: String,
        #[arg(long, default_value = "sunrise")]
        engine: String,
        #[arg(long, default_value = "Default")]
        group: String,
    },
    Export {
        instance_id: String,
        #[arg(long)]
        out: PathBuf,
    },
    Shortcut {
        instance_id: String,
    },
}

#[derive(Subcommand)]
enum EnvAction {
    /// List configured environment variables (global by default, or for a specific instance)
    List {
        #[arg(long)]
        instance: Option<String>,
    },
    /// Set an environment variable (supports KEY=VALUE, RUST_LOG = "debug", or $env.RUST_BACKTRACE = "1")
    Set {
        entry: String,
        #[arg(long)]
        instance: Option<String>,
    },
    /// Remove a configured environment variable by name
    Remove {
        key: String,
        #[arg(long)]
        instance: Option<String>,
    },
    /// Clear all configured environment variables
    Clear {
        #[arg(long)]
        instance: Option<String>,
    },
}

#[derive(Subcommand)]
enum WorldAction {
    List,
    Backup { world: String },
    Copy { world: String },
    Delete { world: String },
}

fn build_service() -> Result<LauncherService> {
    let mut engines = EngineRegistry::new();
    engines.register(Arc::new(SunriseEngine::new()));
    engines.register(Arc::new(HorizonEngine::new()));

    let providers: Vec<Arc<dyn launcher_core::mods::ModProvider>> = vec![
        Arc::new(SunriseModProvider),
        Arc::new(HorizonModProvider),
    ];

    LauncherService::open(engines, providers)
}

fn main() -> Result<()> {
    if let Some(code) = launcher_core::native_mods::horizon_native::maybe_run_rustc_wrapper() {
        std::process::exit(code);
    }
    let cli = Cli::parse();
    let mut service = build_service()?;

    match cli.command {
        Commands::Play {
            instance,
            world,
            run,
            no_build_native,
            env,
        } => {
            let target_id = instance
                .or_else(|| service.selected_instance().map(|i| i.id.clone()))
                .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
            let mut extra_env = Vec::new();
            for item in &env {
                extra_env.push(launcher_core::settings::parse_env_assignment(item)?);
            }
            if run {
                service.launch_instance_with_env(
                    &target_id,
                    world.as_deref(),
                    !no_build_native,
                    &extra_env,
                )?;
                println!("Launched instance '{target_id}'. Waiting for exit...");
                let mut printed_lines = 0usize;
                loop {
                    if let Ok(buf) = service.console.lock() {
                        while printed_lines < buf.lines.len() {
                            let l = &buf.lines[printed_lines];
                            println!(
                                "[{}] [{}] {}",
                                l.timestamp.format("%H:%M:%S"),
                                l.source,
                                l.message
                            );
                            printed_lines += 1;
                        }
                    }
                    if let Some((_, code, elapsed)) = service.poll_active_game() {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        if let Ok(buf) = service.console.lock() {
                            while printed_lines < buf.lines.len() {
                                let l = &buf.lines[printed_lines];
                                println!(
                                    "[{}] [{}] {}",
                                    l.timestamp.format("%H:%M:%S"),
                                    l.source,
                                    l.message
                                );
                                printed_lines += 1;
                            }
                        }
                        if code != Some(0) {
                            anyhow::bail!(
                                "Instance '{target_id}' exited with code {code:?} after {elapsed}s"
                            );
                        }
                        println!("Instance '{target_id}' exited normally after {elapsed}s.");
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            } else {
                let cmd = service.prepare_launch_command_with_env(
                    &target_id,
                    world.as_deref(),
                    &extra_env,
                )?;
                println!("Program: {}", cmd.program.display());
                println!("Args:    {}", cmd.args.join(" "));
                if let Some(wrapper) = cmd.wrapper_command {
                    println!("Wrapper: {wrapper}");
                }
                if !cmd.env.is_empty() {
                    let mut env_pairs: Vec<(&String, &String)> = cmd.env.iter().collect();
                    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
                    let formatted: Vec<String> = env_pairs
                        .into_iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect();
                    println!("Env:     {}", formatted.join(" "));
                }
                match service.native_mod_status(&target_id) {
                    Ok(NativeModStatus::NoNativeMods) => println!("Native:  No enabled native mods"),
                    Ok(NativeModStatus::UpToDate {
                        build_key,
                        built_mod_ids,
                        ..
                    }) => println!(
                        "Native:  Ready ({build_key}, mods: {})",
                        built_mod_ids.join(", ")
                    ),
                    Ok(NativeModStatus::NeedsBuild { reason, .. }) => {
                        println!("Native:  Needs build ({reason})")
                    }
                    Err(e) => println!("Native:  Unavailable ({e})"),
                }
            }
        }
        Commands::Env { action } => match action {
            EnvAction::List { instance } => {
                if let Some(inst_id) = instance {
                    let inst = service
                        .instances
                        .instances
                        .iter()
                        .find(|i| i.id == inst_id)
                        .ok_or_else(|| anyhow::anyhow!("Instance not found: {inst_id}"))?;
                    let mut pairs: Vec<(&String, &String)> =
                        inst.launch_options.env_vars.iter().collect();
                    pairs.sort_by(|a, b| a.0.cmp(b.0));
                    if pairs.is_empty() {
                        println!("No instance environment overrides configured for '{inst_id}'.");
                    } else {
                        for (k, v) in pairs {
                            println!("{k}={v}");
                        }
                    }
                } else if service.settings.env_vars.is_empty() {
                    println!("No global environment variables configured.");
                } else {
                    for (k, v) in &service.settings.env_vars {
                        println!("{k}={v}");
                    }
                }
            }
            EnvAction::Set { entry, instance } => {
                let (k, v) = launcher_core::settings::parse_env_assignment(&entry)?;
                if let Some(inst_id) = instance {
                    let inst = service
                        .instances
                        .instances
                        .iter_mut()
                        .find(|i| i.id == inst_id)
                        .ok_or_else(|| anyhow::anyhow!("Instance not found: {inst_id}"))?;
                    inst.launch_options.env_vars.insert(k.clone(), v.clone());
                    service.save_all()?;
                    println!("Set instance env override for '{inst_id}': {k}={v}");
                } else {
                    service.settings.env_vars.insert(k.clone(), v.clone());
                    service.save_all()?;
                    println!("Set global env: {k}={v}");
                }
            }
            EnvAction::Remove { key, instance } => {
                let clean_key = key
                    .trim()
                    .strip_prefix("$env.")
                    .or_else(|| key.trim().strip_prefix("$env:"))
                    .unwrap_or(key.trim())
                    .to_string();
                if let Some(inst_id) = instance {
                    let inst = service
                        .instances
                        .instances
                        .iter_mut()
                        .find(|i| i.id == inst_id)
                        .ok_or_else(|| anyhow::anyhow!("Instance not found: {inst_id}"))?;
                    if inst.launch_options.env_vars.remove(&clean_key).is_some() {
                        service.save_all()?;
                        println!("Removed instance env override '{clean_key}' from '{inst_id}'.");
                    } else {
                        println!("Environment variable '{clean_key}' not set on '{inst_id}'.");
                    }
                } else if service.settings.env_vars.remove(&clean_key).is_some() {
                    service.save_all()?;
                    println!("Removed global env '{clean_key}'.");
                } else {
                    println!("Global environment variable '{clean_key}' is not set.");
                }
            }
            EnvAction::Clear { instance } => {
                if let Some(inst_id) = instance {
                    let inst = service
                        .instances
                        .instances
                        .iter_mut()
                        .find(|i| i.id == inst_id)
                        .ok_or_else(|| anyhow::anyhow!("Instance not found: {inst_id}"))?;
                    inst.launch_options.env_vars.clear();
                    service.save_all()?;
                    println!("Cleared instance env overrides for '{inst_id}'.");
                } else {
                    service.settings.env_vars.clear();
                    service.save_all()?;
                    println!("Cleared all global environment variables.");
                }
            }
        },
        Commands::RefreshReleases { engine } => {
            let count = service.refresh_engine_releases(&EngineId::new(engine))?;
            service.save_all()?;
            println!("Fetched and saved {count} release(s) over verified HTTPS.");
        }
        Commands::VerifyHash { file, expected } => {
            if let Some(exp) = expected {
                let digest = verify_sha256(&file, &exp)?;
                println!("OK: SHA-256 matches ({digest})");
            } else {
                let digest = sha256_file(&file)?;
                println!("SHA-256: {digest}");
            }
        }
        Commands::Virustotal { file, open } => {
            let digest = sha256_file(&file)?;
            let link = virustotal_file_url(&digest)?;
            println!("SHA-256:    {digest}");
            println!("VirusTotal: {link}");
            if open {
                open_safe_url_in_browser(&link)?;
            }
        }
        Commands::VerifyUrl { url } => {
            let safe = verify_safe_url(&url)?;
            println!("SAFE HTTPS URL: {}", safe.as_str());
        }
        Commands::ShareLog => {
            let url = service.share_scrubbed_log()?;
            println!("Shared scrubbed log: {url}");
        }
        Commands::Profile { action } => match action {
            ProfileAction::List => {
                let active = service.profiles.active_profile_id.clone();
                for p in &service.profiles.profiles {
                    let mark = if active.as_deref() == Some(p.id.as_str()) {
                        "*"
                    } else {
                        " "
                    };
                    println!("{mark} {} (offline UUID: {})", p.username, p.offline_uuid);
                }
            }
            ProfileAction::Add { username } => {
                let p = service.profiles.add_profile(username);
                service.save_all()?;
                println!("Added offline profile '{}' ({})", p.username, p.offline_uuid);
            }
            ProfileAction::Select { name_or_id } => {
                if service.profiles.select(&name_or_id) {
                    service.save_all()?;
                    println!("Selected profile '{name_or_id}'");
                } else {
                    anyhow::bail!("Profile not found: {name_or_id}");
                }
            }
        },
        Commands::Instance { action } => match action {
            InstanceAction::List => {
                for inst in &service.instances.instances {
                    println!(
                        "{} | {} [{}] | group: {} | played: {}",
                        inst.id,
                        inst.name,
                        inst.engine,
                        inst.group,
                        inst.formatted_play_time()
                    );
                }
            }
            InstanceAction::Create {
                name,
                engine,
                group,
            } => {
                let engine_id = EngineId::new(&engine);
                if service.engines.get(&engine_id).is_none() {
                    let known: Vec<String> = service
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
                let inst = Instance::new(name, group, engine_id, &service.data_root());
                std::fs::create_dir_all(&inst.game_dir)?;
                println!("Created instance '{}' ({})", inst.name, inst.id);
                service.instances.instances.push(inst);
                service.save_all()?;
            }
            InstanceAction::Export { instance_id, out } => {
                let count = service.instances.export_instance(&instance_id, &out)?;
                println!("Exported {count} file(s) to {}", out.display());
            }
            InstanceAction::Shortcut { instance_id } => {
                let inst = service
                    .instances
                    .instances
                    .iter()
                    .find(|i| i.id == instance_id)
                    .ok_or_else(|| anyhow::anyhow!("Instance not found: {instance_id}"))?;
                let path = create_desktop_shortcut(inst)?;
                println!("Created desktop shortcut: {}", path.display());
            }
        },
        Commands::Mods {
            engine,
            query,
            live,
            install,
            remove,
            toggle,
        } => {
            if let Some(path) = remove {
                launcher_core::mods::remove_installed_mod(&path)?;
                println!("Removed {}", path.display());
            } else if let Some(path) = toggle {
                let new_path = if let Some(inst) = service.selected_instance() {
                    launcher_core::mods::toggle_installed_mod_for_instance(
                        &path,
                        &inst.game_dir,
                        &inst.engine,
                    )?
                } else {
                    launcher_core::mods::toggle_installed_mod(&path)?
                };
                println!("Toggled -> {}", new_path.display());
            } else {
                let engine_id = engine
                    .map(EngineId::new)
                    .or_else(|| service.selected_instance().map(|i| i.engine.clone()))
                    .unwrap_or_else(|| EngineId::new("sunrise"));
                let mut found = Vec::new();
                for kind in [
                    ModKind::NativeMod,
                    ModKind::ContentMod,
                    ModKind::ResourcePack,
                    ModKind::ShaderPack,
                    ModKind::DataPack,
                ] {
                    if live {
                        if let Ok(items) = service.search_live_modrinth(&query, kind, &engine_id) {
                            found.extend(items);
                        }
                    } else {
                        found.extend(service.discover_mods(&query, kind, &engine_id));
                    }
                }
                if let Some(target_id) = install {
                    let entry = found
                        .into_iter()
                        .find(|m| m.id == target_id || m.name.eq_ignore_ascii_case(&target_id))
                        .ok_or_else(|| anyhow::anyhow!("Mod/pack not found: {target_id}"))?;
                    if let Some(inst) = service.selected_instance()
                        && !entry.compatible_engines.is_empty()
                        && !entry.compatible_engines.contains(&inst.engine)
                    {
                        let supported: Vec<&str> = entry
                            .compatible_engines
                            .iter()
                            .map(EngineId::as_str)
                            .collect();
                        anyhow::bail!(
                            "Mod/pack '{}' targets [{}], which is incompatible with selected instance '{}' (engine '{}')",
                            entry.name,
                            supported.join(", "),
                            inst.name,
                            inst.engine
                        );
                    }
                    let installed = service.install_mod_into_selected(&entry)?;
                    println!(
                        "Installed '{}' ({})",
                        installed.name,
                        installed
                            .installed_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    );
                } else {
                    for m in found {
                        println!(
                            "[{}] {} ({}) v{} [{}] — {}",
                            m.kind.label(),
                            m.name,
                            m.id,
                            m.version,
                            m.source,
                            m.summary
                        );
                    }
                }
            }
        }
        Commands::Native { action } => match action {
            NativeAction::Status { instance } => {
                let target_id = instance
                    .or_else(|| service.selected_instance().map(|i| i.id.clone()))
                    .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
                match service.native_mod_status(&target_id)? {
                    NativeModStatus::NoNativeMods => {
                        println!("No enabled native Rust mods for instance '{target_id}'.");
                    }
                    NativeModStatus::UpToDate {
                        base_version,
                        build_key,
                        binary_path,
                        built_mod_ids,
                        left_out,
                    } => {
                        println!("Status:   Up to date ({build_key})");
                        println!("Base:     {base_version}");
                        println!("Binary:   {}", binary_path.display());
                        println!("Compiled: {}", built_mod_ids.join(", "));
                        for m in left_out {
                            println!("Left out: {} ({}) — {}", m.id, m.version, m.reason);
                        }
                    }
                    NativeModStatus::NeedsBuild {
                        base_version,
                        enabled_mods,
                        reason,
                    } => {
                        println!("Status: Needs build");
                        println!("Base:   {base_version}");
                        println!("Mods:   {}", enabled_mods.join(", "));
                        println!("Reason: {reason}");
                    }
                }
            }
            NativeAction::Check { instance } => {
                let target_id = instance
                    .or_else(|| service.selected_instance().map(|i| i.id.clone()))
                    .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
                let report = service.check_native_mods(&target_id)?;
                println!(
                    "Base: {} (commit {}) • Route: {}",
                    report.base_version,
                    report.commit,
                    report
                        .route
                        .map(|r| r.as_str().to_string())
                        .unwrap_or_else(|| "none".into())
                );
                for m in &report.mods {
                    let verdict = match &m.status {
                        ModCheckVerdict::MadeFor => "MADE_FOR".into(),
                        ModCheckVerdict::Fits { made_for } => format!("FITS (built for {made_for})"),
                        ModCheckVerdict::Incompatible { reason } => format!("INCOMPATIBLE: {reason}"),
                        ModCheckVerdict::Refused { reason } => format!("REFUSED: {reason}"),
                    };
                    println!("  {} v{} ({}) -> {}", m.name, m.version, m.id, verdict);
                }
            }
            NativeAction::Build {
                instance,
                strict,
                mixins_from_source,
                mods_dir,
                server_out,
            } => {
                let target_id = instance
                    .or_else(|| service.selected_instance().map(|i| i.id.clone()))
                    .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
                let options = NativeBuildOptions {
                    skip_incompatible: !strict,
                    mixins_from_source,
                    override_mods_dir: mods_dir.clone(),
                };
                if let Some(out_dir) = server_out {
                    let _ = service.ensure_instance_build_installed(&target_id)?;
                    let inst = service
                        .instances
                        .instances
                        .iter()
                        .find(|i| i.id == target_id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("Instance not found: {target_id}"))?;
                    let base_build = service
                        .resolve_build_for_instance(&inst)
                        .ok_or_else(|| anyhow::anyhow!("No base build resolved for {}", inst.engine))?;
                    let mods_folder = mods_dir.unwrap_or_else(|| {
                        inst.game_dir.join(ModKind::NativeMod.folder_name(&inst.engine))
                    });
                    let cancel = NativeBuildCancellation::new();
                    let srv_bin = build_server_native_mods(
                        &service.data_root(),
                        &inst.engine,
                        &base_build,
                        &mods_folder,
                        &out_dir,
                        &options,
                        &cancel,
                        &|step| println!("[native] {}", step.display_text()),
                        &service.console,
                    )?;
                    println!("Exported native-modded server binary -> {}", srv_bin.display());
                } else {
                    let cancel = NativeBuildCancellation::new();
                    let outcome = service.build_native_mods(
                        &target_id,
                        options,
                        cancel,
                        |step| println!("[native] {}", step.display_text()),
                    )?;
                    println!(
                        "{}: {} -> {}",
                        if outcome.reused { "Reused" } else { "Built" },
                        outcome.build_key,
                        outcome.binary_path.display()
                    );
                    println!("Compiled mods: {}", outcome.built_mods.join(", "));
                    for m in outcome.left_out {
                        println!("Skipped: {} ({}) — {}", m.id, m.version, m.reason);
                    }
                }
            }
            NativeAction::Import { path } => {
                let entry = service.import_local_native_mod_into_selected(&path)?;
                println!(
                    "Imported '{}' ({}) v{} -> {} (SHA-256: {})",
                    entry.name,
                    entry.id,
                    entry.version,
                    entry
                        .installed_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    entry.sha256.unwrap_or_else(|| "dir".into())
                );
            }
            NativeAction::ClearCache { all } => {
                let freed = if all {
                    StorageReport::clear_all_native_data(&service.data_root())?
                } else {
                    StorageReport::clear_native_caches(&service.data_root())?
                };
                println!("Cleared native cache: freed {}", format_bytes(freed));
            }
        },
        Commands::DetectMc => {
            let installs = service.detect_minecraft_installations();
            if installs.is_empty() {
                println!("No Minecraft installations detected.");
            } else {
                for mc in installs {
                    println!(
                        "{} | {} | versions: {} | assets: {} | libs: {}",
                        mc.source,
                        mc.root_dir.display(),
                        if mc.versions.is_empty() {
                            "none".to_string()
                        } else {
                            mc.versions.join(", ")
                        },
                        mc.has_assets,
                        mc.has_libraries
                    );
                }
            }
        }
        Commands::Prepare {
            minecraft,
            server_jar,
        } => {
            let out = service.prepare_selected_instance_resources(
                minecraft.as_deref(),
                server_jar.as_deref(),
            )?;
            println!("Prepared resources at {}", out.display());
        }
        Commands::ImportMc { path } => {
            let count = service.import_minecraft_into_selected(&path)?;
            println!("Imported {count} file(s) from {}", path.display());
        }
        Commands::ImportBuild { path, engine } => {
            let engine_id = EngineId::new(engine);
            let build = service.import_local_build(&path, &engine_id)?;
            println!(
                "Imported build {} for {} -> {:?}",
                build.version, build.engine, build.binary_path
            );
        }
        Commands::Screenshots { action } => match action {
            ScreenshotAction::List => {
                let list = service.screenshots_for_selected();
                if list.is_empty() {
                    println!("No screenshots found.");
                } else {
                    for s in list {
                        println!(
                            "{} ({}) — {}",
                            s.name,
                            format_bytes(s.size_bytes),
                            s.path.display()
                        );
                    }
                }
            }
            ScreenshotAction::Delete { name } => {
                let list = service.screenshots_for_selected();
                let entry = list
                    .into_iter()
                    .find(|s| s.name == name)
                    .ok_or_else(|| anyhow::anyhow!("Screenshot not found: {name}"))?;
                launcher_core::screenshots::delete_screenshot(&entry.path)?;
                println!("Deleted screenshot '{name}'");
            }
        },
        Commands::Server { action } => match action {
            ServerAction::List => {
                for srv in &service.servers.servers {
                    println!(
                        "{} | {} [{}] | port {} | running: {}",
                        srv.id,
                        srv.name,
                        srv.engine,
                        srv.settings.port,
                        service.active_servers.contains_key(&srv.id)
                    );
                }
            }
            ServerAction::Create { name, engine, port } => {
                let mut srv = service.create_server(&name, EngineId::new(engine))?;
                if port != srv.settings.port {
                    if let Some(s) = service.servers.servers.iter_mut().find(|s| s.id == srv.id) {
                        s.settings.port = port;
                        srv.settings.port = port;
                    }
                    service.save_all()?;
                }
                println!("Created server '{}' ({}) on port {}", srv.name, srv.id, srv.settings.port);
            }
            ServerAction::Start { id } => {
                service.start_server(&id)?;
                println!("Started server '{id}'");
            }
            ServerAction::Stop { id } => {
                service.stop_server(&id)?;
                println!("Stopped server '{id}'");
            }
            ServerAction::Backup { id } => {
                let backup = service.backup_server(&id)?;
                println!("Backed up server: {}", backup.filename);
            }
        },
        Commands::Worlds { action } => {
            let inst = service
                .selected_instance()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
            match action {
                WorldAction::List => {
                    for w in list_worlds(&inst.game_dir) {
                        println!(
                            "{} ({}) — {} datapack(s)",
                            w.display_name,
                            format_bytes(w.size_bytes),
                            w.datapacks.len()
                        );
                    }
                }
                WorldAction::Backup { world } => {
                    let zip_path = backup_world(&inst.game_dir, &world)?;
                    println!("Backed up world to {}", zip_path.display());
                }
                WorldAction::Copy { world } => {
                    let dst = copy_world(&inst.game_dir, &world)?;
                    println!("Copied world to {}", dst.display());
                }
                WorldAction::Delete { world } => {
                    delete_world(&inst.game_dir, &world)?;
                    println!("Deleted world '{world}'");
                }
            }
        }
        Commands::Storage { clear_cache } => {
            if clear_cache {
                let freed = StorageReport::clear_caches(&service.data_root())?;
                println!("Cleared caches: freed {}", format_bytes(freed));
            }
            let report = service.storage_report();
            println!("Total:     {}", format_bytes(report.total_bytes()));
            println!("Builds:    {}", format_bytes(report.builds_bytes));
            println!("Instances: {}", format_bytes(report.instances_bytes));
            println!("Servers:   {}", format_bytes(report.servers_bytes));
            println!("Native:    {}", format_bytes(report.native_bytes));
            println!("Caches:    {}", format_bytes(report.caches_bytes));
        }
        Commands::UpdateLauncher => {
            launcher_core::self_update::cleanup_old_update_files();
            let info = launcher_core::self_update::check_launcher_update()?;
            println!("Downloading {} ({})...", info.tag, info.asset_name);
            let exe = launcher_core::self_update::download_and_install_update(
                &info,
                &service.data_root(),
            )?;
            println!("Updated executable in place: {}", exe.display());
        }
    }

    Ok(())
}
