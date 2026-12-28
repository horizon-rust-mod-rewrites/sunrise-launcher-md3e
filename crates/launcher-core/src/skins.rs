//! Local-only skin library (no Microsoft or Mojang skin upload services).

use crate::profile::ArmModel;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSkin {
    pub name: String,
    pub path: PathBuf,
    pub arm_model: ArmModel,
}

pub fn list_saved_skins(data_root: &Path, profile_id: &str) -> Vec<SavedSkin> {
    let dir = data_root.join("saved-skins").join(profile_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png") {
                let name = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Skin".into());
                Some(SavedSkin {
                    name,
                    path: p,
                    arm_model: ArmModel::Classic,
                })
            } else {
                None
            }
        })
        .collect()
}

pub fn import_skin_png(
    data_root: &Path,
    profile_id: &str,
    source_png: &Path,
    arm_model: ArmModel,
) -> Result<SavedSkin> {
    if !source_png.is_file() {
        anyhow::bail!("Skin PNG file not found: {}", source_png.display());
    }
    let dir = data_root.join("saved-skins").join(profile_id);
    std::fs::create_dir_all(&dir)?;
    let filename = source_png
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Invalid skin PNG path"))?;
    let dest = dir.join(filename);
    let same_file = match (std::fs::canonicalize(source_png), std::fs::canonicalize(&dest)) {
        (Ok(a), Ok(b)) => a == b,
        _ => source_png == dest,
    };
    if !same_file {
        std::fs::copy(source_png, &dest)?;
    }
    let name = dest
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Custom Skin".into());
    Ok(SavedSkin {
        name,
        path: dest,
        arm_model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_skin_png_does_not_truncate_when_reimporting_same_file() {
        let root = std::env::temp_dir().join(format!("sunrise-skin-test-{}", uuid::Uuid::new_v4()));
        let saved_dir = root.join("saved-skins").join("prof1");
        std::fs::create_dir_all(&saved_dir).unwrap();
        let existing = saved_dir.join("hero.png");
        let bytes = b"\x89PNG\r\n\x1a\nfake-skin-data";
        std::fs::write(&existing, bytes).unwrap();

        let imported = import_skin_png(&root, "prof1", &existing, ArmModel::Classic).unwrap();
        assert_eq!(imported.path, existing);
        assert_eq!(std::fs::read(&existing).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&root);
    }
}
