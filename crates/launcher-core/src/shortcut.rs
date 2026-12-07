//! Cross-platform desktop shortcut creation for launching an instance directly.

use crate::instance::Instance;
use anyhow::Result;
use std::path::PathBuf;

pub fn create_desktop_shortcut(instance: &Instance) -> Result<PathBuf> {
    let desktop_dir = std::env::var("SUNRISE_LAUNCHER_DESKTOP")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs::desktop_dir().unwrap_or_else(|| PathBuf::from(".")));
    std::fs::create_dir_all(&desktop_dir)?;

    let filename = format!("sunrise-md3e-{}.desktop", instance.id);
    let path = desktop_dir.join(filename);
    let content = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec=sunrise-launcher-cli play --instance {}\nCategories=Game;\nComment=Launch {} ({})\n",
        instance.name,
        instance.id,
        instance.name,
        instance.engine.as_str()
    );
    std::fs::write(&path, content)?;
    Ok(path)
}
