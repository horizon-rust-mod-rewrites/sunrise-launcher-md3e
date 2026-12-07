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
    let dir = data_root.join("saved-skins").join(profile_id);
    std::fs::create_dir_all(&dir)?;
    let filename = source_png
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Invalid skin PNG path"))?;
    let dest = dir.join(filename);
    std::fs::copy(source_png, &dest)?;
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
