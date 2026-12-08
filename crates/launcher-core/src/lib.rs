//! Decoupled, engine-agnostic core for Sunrise Launcher MD3E.
//!
//! All engine-specific knowledge (Sunrise vs Horizon Rust vs future engines) is
//! isolated behind the [`engine::EngineAdapter`] trait, while authentication is
//! strictly local-only via [`profile::LocalProfile`] (no Microsoft/MSA login).

pub mod builds;
pub mod console;
pub mod engine;
pub mod i18n;
pub mod instance;
pub mod mc_install;
pub mod mods;
pub mod native_mods;
pub mod net;
pub mod process;
pub mod profile;
pub mod screenshots;
pub mod security;
pub mod self_update;
pub mod servers;
pub mod service;
pub mod settings;
pub mod shortcut;
pub mod skins;
pub mod storage;
pub mod worlds;

pub use engine::{EngineAdapter, EngineCapabilities, EngineId, EngineRegistry};
pub use profile::{ArmModel, LocalProfile, ProfileStore};
pub use service::LauncherService;
