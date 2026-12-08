//! Per-instance screenshots: listing and deleting pictures saved in `screenshots/`.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScreenshotEntry {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub taken_at: Option<DateTime<Utc>>,
}

pub fn list_screenshots(instance_dir: &Path) -> Vec<ScreenshotEntry> {
    let dir = instance_dir.join("screenshots");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut shots: Vec<ScreenshotEntry> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some(ScreenshotEntry {
                name: e.file_name().to_string_lossy().to_string(),
                path: p,
                size_bytes: meta.len(),
                taken_at: meta.modified().ok().map(DateTime::<Utc>::from),
            })
        })
        .collect();
    shots.sort_by_key(|s| std::cmp::Reverse(s.taken_at));
    shots
}

pub fn delete_screenshot(path: &Path) -> Result<()> {
    if path.is_file() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}
