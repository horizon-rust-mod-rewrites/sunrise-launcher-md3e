//! Per-instance single-player worlds: listing, backup, copy, delete, and data packs.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorldSummary {
    pub folder_name: String,
    pub display_name: String,
    pub path: PathBuf,
    pub game_mode: String,
    pub size_bytes: u64,
    pub last_modified: Option<DateTime<Utc>>,
    pub datapacks: Vec<String>,
}

/// Validates that a world folder name is a single normal directory name with no path traversal.
pub fn validate_world_folder(world_folder: &str) -> Result<()> {
    if world_folder.is_empty() || world_folder.contains(['/', '\\']) {
        anyhow::bail!("Invalid world folder name: '{world_folder}'");
    }
    let mut comps = Path::new(world_folder).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => anyhow::bail!("Invalid world folder name: '{world_folder}'"),
    }
}

pub fn list_worlds(instance_dir: &Path) -> Vec<WorldSummary> {
    let saves_dir = instance_dir.join("saves");
    let Ok(entries) = std::fs::read_dir(&saves_dir) else {
        return Vec::new();
    };

    let mut worlds = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let path = entry.path();
        let folder_name = entry.file_name().to_string_lossy().to_string();
        let size_bytes = dir_size(&path);
        let last_modified = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .map(DateTime::<Utc>::from);
        let datapacks = list_world_datapacks(&path);

        worlds.push(WorldSummary {
            display_name: folder_name.clone(),
            folder_name,
            path,
            game_mode: "Survival".into(),
            size_bytes,
            last_modified,
            datapacks,
        });
    }
    worlds.sort_by_key(|a| std::cmp::Reverse(a.last_modified));
    worlds
}

pub fn list_world_datapacks(world_dir: &Path) -> Vec<String> {
    let dp_dir = world_dir.join("datapacks");
    let Ok(entries) = std::fs::read_dir(dp_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

pub fn backup_world(instance_dir: &Path, world_folder: &str) -> Result<PathBuf> {
    validate_world_folder(world_folder)?;
    let world_dir = instance_dir.join("saves").join(world_folder);
    if !world_dir.exists() {
        anyhow::bail!("World not found: {world_folder}");
    }
    let backups_dir = instance_dir.join("backups");
    std::fs::create_dir_all(&backups_dir)?;
    let ts = Utc::now().format("%Y-%m-%d_%H-%M-%S");
    let out_path = backups_dir.join(format!("{ts}_{world_folder}.zip"));
    let file = std::fs::File::create(&out_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip_dir_recursive(&mut zip, &world_dir, &world_dir, options)?;
    zip.finish()?;
    Ok(out_path)
}

pub fn copy_world(instance_dir: &Path, world_folder: &str) -> Result<PathBuf> {
    validate_world_folder(world_folder)?;
    let src = instance_dir.join("saves").join(world_folder);
    if !src.exists() {
        anyhow::bail!("World not found: {world_folder}");
    }
    let mut suffix = 1usize;
    let dst = loop {
        let candidate = instance_dir
            .join("saves")
            .join(format!("{world_folder} ({suffix})"));
        if !candidate.exists() {
            break candidate;
        }
        suffix += 1;
    };
    copy_dir_recursive(&src, &dst)?;
    Ok(dst)
}

pub fn delete_world(instance_dir: &Path, world_folder: &str) -> Result<()> {
    validate_world_folder(world_folder)?;
    let target = instance_dir.join("saves").join(world_folder);
    if target.exists() {
        std::fs::remove_dir_all(&target)?;
    }
    Ok(())
}

fn dir_size(path: &Path) -> u64 {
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
                dir_size(&e.path())
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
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
            copy_dir_recursive(&p, &target)?;
        } else if ft.is_file() {
            std::fs::copy(&p, &target)?;
        }
    }
    Ok(())
}

fn zip_dir_recursive<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    base: &Path,
    dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            zip_dir_recursive(zip, base, &p, options)?;
        } else if ft.is_file() {
            let rel = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            zip.start_file(rel, options)?;
            zip.write_all(&std::fs::read(&p)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_world_folder_path_traversal() {
        let dir = std::env::temp_dir().join(format!("sunrise-world-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("saves")).unwrap();
        std::fs::create_dir_all(dir.join("outside")).unwrap();

        for bad in ["", ".", "..", "../outside", "a/b", r"..\outside", "/abs"] {
            assert!(backup_world(&dir, bad).is_err(), "backup should reject {bad}");
            assert!(copy_world(&dir, bad).is_err(), "copy should reject {bad}");
            assert!(delete_world(&dir, bad).is_err(), "delete should reject {bad}");
        }
        assert!(dir.join("outside").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
