//! Data folder location pointer, storage report, cache cleanup, and safe relocation.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataLocation {
    pub root_dir: PathBuf,
}

impl DataLocation {
    pub fn default_root() -> PathBuf {
        if let Ok(override_path) = std::env::var("SUNRISE_LAUNCHER_HOME") {
            if !override_path.trim().is_empty() {
                return PathBuf::from(override_path);
            }
        }
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("sunrise-launcher-md3e")
    }

    pub fn pointer_file() -> PathBuf {
        if let Ok(p) = std::env::var("SUNRISE_LAUNCHER_LOCATION_FILE") {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("sunrise-launcher-md3e")
            .join("location.json")
    }

    pub fn resolve() -> Self {
        let pointer = Self::pointer_file();
        if let Ok(raw) = std::fs::read_to_string(&pointer) {
            if let Ok(loc) = serde_json::from_str::<Self>(&raw) {
                return loc;
            }
        }
        Self {
            root_dir: Self::default_root(),
        }
    }

    pub fn relocate_to(&mut self, new_root: &Path) -> Result<()> {
        if new_root.exists() && std::fs::read_dir(new_root)?.next().is_some() {
            anyhow::bail!("Destination folder must be empty before relocation");
        }
        std::fs::create_dir_all(new_root)?;
        if self.root_dir.exists() {
            copy_recursive(&self.root_dir, new_root)?;
        }
        self.root_dir = new_root.to_path_buf();
        let pointer = Self::pointer_file();
        if let Some(parent) = pointer.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(pointer, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StorageReport {
    pub builds_bytes: u64,
    pub instances_bytes: u64,
    pub caches_bytes: u64,
    pub servers_bytes: u64,
}

impl StorageReport {
    pub fn scan(root: &Path) -> Self {
        Self {
            builds_bytes: folder_bytes(&root.join("builds")),
            instances_bytes: folder_bytes(&root.join("instances")),
            caches_bytes: folder_bytes(&root.join("cache")),
            servers_bytes: folder_bytes(&root.join("servers")),
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.builds_bytes + self.instances_bytes + self.caches_bytes + self.servers_bytes
    }

    pub fn clear_caches(root: &Path) -> Result<u64> {
        let cache = root.join("cache");
        let freed = folder_bytes(&cache);
        if cache.exists() {
            std::fs::remove_dir_all(&cache)?;
            std::fs::create_dir_all(&cache)?;
        }
        Ok(freed)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes >= GB {
        format!("{:.2} GiB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MiB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KiB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn folder_bytes(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                folder_bytes(&p)
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_recursive(&p, &target)?;
        } else {
            std::fs::copy(&p, &target)?;
        }
    }
    Ok(())
}
