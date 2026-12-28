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
        if let Ok(override_path) = std::env::var("SUNRISE_LAUNCHER_HOME")
            && !override_path.trim().is_empty()
        {
            return PathBuf::from(override_path);
        }
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("sunrise-launcher-md3e")
    }

    pub fn pointer_file() -> PathBuf {
        if let Ok(p) = std::env::var("SUNRISE_LAUNCHER_LOCATION_FILE")
            && !p.trim().is_empty()
        {
            return PathBuf::from(p);
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("sunrise-launcher-md3e")
            .join("location.json")
    }

    pub fn resolve() -> Self {
        let pointer = Self::pointer_file();
        if let Ok(raw) = std::fs::read_to_string(&pointer)
            && let Ok(loc) = serde_json::from_str::<Self>(&raw)
        {
            return loc;
        }
        Self {
            root_dir: Self::default_root(),
        }
    }

    pub fn relocate_to(&mut self, new_root: &Path) -> Result<()> {
        let pointer = Self::pointer_file();
        self.relocate_to_with_pointer(new_root, &pointer)
    }

    pub fn relocate_to_with_pointer(&mut self, new_root: &Path, pointer: &Path) -> Result<()> {
        let current_norm = normalize_against_existing(&self.root_dir);
        let dest_norm = normalize_against_existing(new_root);
        if dest_norm == current_norm || dest_norm.starts_with(&current_norm) {
            anyhow::bail!(
                "Cannot relocate data folder '{}' into itself or a subdirectory '{}'",
                self.root_dir.display(),
                new_root.display()
            );
        }
        if new_root.exists() && std::fs::read_dir(new_root)?.next().is_some() {
            anyhow::bail!("Destination folder must be empty before relocation");
        }
        std::fs::create_dir_all(new_root)?;
        if self.root_dir.exists() {
            copy_recursive(&self.root_dir, new_root)?;
        }
        self.root_dir = new_root.to_path_buf();
        if let Some(parent) = pointer.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(pointer, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

fn normalize_against_existing(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = abs.as_path();
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    base
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StorageReport {
    pub builds_bytes: u64,
    pub instances_bytes: u64,
    pub caches_bytes: u64,
    pub servers_bytes: u64,
    #[serde(default)]
    pub native_bytes: u64,
}

impl StorageReport {
    pub fn scan(root: &Path) -> Self {
        Self {
            builds_bytes: folder_bytes(&root.join("builds")),
            instances_bytes: folder_bytes(&root.join("instances")),
            caches_bytes: folder_bytes(&root.join("cache")),
            servers_bytes: folder_bytes(&root.join("servers")),
            native_bytes: folder_bytes(&root.join("native")),
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.builds_bytes
            + self.instances_bytes
            + self.caches_bytes
            + self.servers_bytes
            + self.native_bytes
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

    pub fn clear_native_caches(root: &Path) -> Result<u64> {
        let mut freed = 0u64;
        for sub in ["w", "tmp"] {
            let dir = root.join("native").join(sub);
            if dir.exists() {
                freed = freed.saturating_add(folder_bytes(&dir));
                std::fs::remove_dir_all(&dir)?;
            }
        }
        Ok(freed)
    }

    pub fn clear_all_native_data(root: &Path) -> Result<u64> {
        let dir = root.join("native");
        let freed = folder_bytes(&dir);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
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
            let Ok(ft) = e.file_type() else {
                return 0;
            };
            if ft.is_symlink() {
                0
            } else if ft.is_dir() {
                folder_bytes(&e.path())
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
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_recursive(&p, &target)?;
        } else if ft.is_file() {
            std::fs::copy(&p, &target)?;
        }
    }
    Ok(())
}

/// Opens a local directory or file in the OS file manager without invoking a shell.
pub fn open_path_in_file_manager(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;

    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open").arg(path).spawn();

    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(path).spawn();

    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("explorer").arg(path).spawn();

    status.map_err(|e| anyhow::anyhow!("Failed to open '{}': {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocate_to_rejects_self_or_subdirectory() {
        let dir = std::env::temp_dir().join(format!("sunrise-reloc-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut loc = DataLocation {
            root_dir: dir.clone(),
        };
        assert!(loc.relocate_to(&dir).is_err());
        assert!(loc.relocate_to(&dir.join("sub")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
