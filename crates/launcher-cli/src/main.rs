//! Headless CLI sharing the exact same decoupled [`LauncherService`] as the GPUI MD3E app.

use anyhow::Result;
use clap::{Parser, Subcommand};
use engine_horizon::{HorizonEngine, HorizonModProvider};
use engine_sunrise::{SunriseEngine, SunriseModProvider};
use launcher_core::engine::{EngineId, EngineRegistry};
use launcher_core::instance::Instance;
use launcher_core::mods::ModKind;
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
        #[arg(long, default_value = "sunrise")]
        engine: String,
        #[arg(long, default_value = "")]
        query: String,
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
    let cli = Cli::parse();
    let mut service = build_service()?;

    match cli.command {
        Commands::Play {
            instance,
            world,
            run,
        } => {
            let target_id = instance
                .or_else(|| service.selected_instance().map(|i| i.id.clone()))
                .ok_or_else(|| anyhow::anyhow!("No instance selected"))?;
            if run {
                service.launch_instance(&target_id, world.as_deref())?;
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
                let cmd = service.prepare_launch_command(&target_id, world.as_deref())?;
                println!("Program: {}", cmd.program.display());
                println!("Args:    {}", cmd.args.join(" "));
                if let Some(wrapper) = cmd.wrapper_command {
                    println!("Wrapper: {wrapper}");
                }
            }
        }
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
        Commands::Mods { engine, query } => {
            let engine_id = EngineId::new(engine);
            for kind in [
                ModKind::NativeMod,
                ModKind::ContentMod,
                ModKind::ResourcePack,
                ModKind::ShaderPack,
                ModKind::DataPack,
            ] {
                let found = service.discover_mods(&query, kind, &engine_id);
                for m in found {
                    println!(
                        "[{}] {} v{} ({}) — {}",
                        m.kind.label(),
                        m.name,
                        m.version,
                        m.source,
                        m.summary
                    );
                }
            }
        }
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
            println!("Caches:    {}", format_bytes(report.caches_bytes));
        }
    }

    Ok(())
}
