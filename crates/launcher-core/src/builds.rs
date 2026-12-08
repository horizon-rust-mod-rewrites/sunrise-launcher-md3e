//! Release channels, installed game builds, SHA-256 verification, and local build imports.

use crate::engine::EngineId;
use crate::security::sha256_file;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BuildChannel {
    #[default]
    Stable,
    Nightly,
    Dev,
    Imported,
}

impl BuildChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Nightly => "Nightly",
            Self::Dev => "Dev",
            Self::Imported => "Imported (Unsigned)",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameBuild {
    pub id: String,
    pub engine: EngineId,
    pub version: String,
    pub channel: BuildChannel,
    pub installed: bool,
    pub prepared: bool,
    pub extras_enabled: bool,
    pub binary_path: Option<PathBuf>,
    #[serde(default)]
    pub resources_dir: Option<PathBuf>,
    pub download_url: Option<String>,
    pub sha256: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildCatalog {
    pub builds: Vec<GameBuild>,
}

impl BuildCatalog {
    pub fn for_engine(&self, engine: &EngineId) -> Vec<&GameBuild> {
        self.builds.iter().filter(|b| &b.engine == engine).collect()
    }

    pub fn latest_for(&self, engine: &EngineId, channel: BuildChannel) -> Option<&GameBuild> {
        let best_in = |exact_channel: Option<BuildChannel>| {
            self.builds
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    &b.engine == engine && exact_channel.is_none_or(|ch| b.channel == ch)
                })
                .max_by_key(|(idx, b)| {
                    let priority: u8 =
                        if b.installed && b.binary_path.as_ref().is_some_and(|p| p.exists()) {
                            2
                        } else if b.download_url.as_deref().is_some_and(is_real_archive_url) {
                            1
                        } else {
                            0
                        };
                    (priority, b.published_at, std::cmp::Reverse(*idx))
                })
                .map(|(_, b)| b)
        };

        best_in(Some(channel)).or_else(|| best_in(None))
    }

    pub fn upsert_builds(&mut self, incoming: Vec<GameBuild>) {
        for b in incoming {
            if let Some(existing) = self.builds.iter_mut().find(|e| e.id == b.id) {
                if existing.download_url.is_none()
                    || b.download_url.as_deref().is_some_and(is_real_archive_url)
                {
                    existing.download_url = b.download_url;
                }
                if b.sha256.is_some() && (existing.sha256.is_none() || b.installed) {
                    existing.sha256 = b.sha256;
                }
                if b.commit.is_some() {
                    existing.commit = b.commit;
                }
                if b.published_at.is_some() {
                    existing.published_at = b.published_at;
                }
                if b.prepared {
                    existing.prepared = true;
                }
                if b.resources_dir.is_some() {
                    existing.resources_dir = b.resources_dir;
                }
                if b.installed && b.binary_path.is_some() {
                    existing.installed = true;
                    existing.binary_path = b.binary_path;
                    existing.channel = b.channel;
                }
            } else {
                self.builds.push(b);
            }
        }
    }

    /// Registers a locally imported client binary or archive as `imported-<date>-<short_sha>`
    /// and computes its SHA-256 checksum. Archives (`.zip`, `.tar.gz`, `.tgz`) are extracted to
    /// locate the client executable.
    pub fn import_local_build(
        &mut self,
        engine: EngineId,
        source_path: &Path,
        dest_root: &Path,
    ) -> Result<GameBuild> {
        let digest = sha256_file(source_path)?;
        let short_sha = &digest[..8];
        let date = Utc::now().format("%Y%m%d");
        let version = format!("imported-{date}-{short_sha}");
        let target_dir = dest_root.join("builds").join(engine.as_str()).join(&version);
        std::fs::create_dir_all(&target_dir)?;
        let filename = source_path
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("game-client"));
        let dest_file = target_dir.join(filename);
        std::fs::copy(source_path, &dest_file)?;

        let lower_name = filename.to_string_lossy().to_ascii_lowercase();
        let dest_bin = if lower_name.ends_with(".zip")
            || lower_name.ends_with(".tar.gz")
            || lower_name.ends_with(".tgz")
        {
            crate::net::extract_build_archive(&dest_file, &target_dir.join("extracted"), &engine)?
        } else {
            crate::net::ensure_executable_permissions(&dest_file);
            dest_file
        };

        let id = format!("{}:{}", engine.as_str(), version);
        let extras_enabled = engine.as_str() == "sunrise";
        let build = GameBuild {
            id: id.clone(),
            engine,
            version,
            channel: BuildChannel::Imported,
            installed: true,
            prepared: false,
            extras_enabled,
            binary_path: Some(dest_bin),
            resources_dir: None,
            download_url: None,
            sha256: Some(digest),
            commit: None,
            published_at: Some(Utc::now()),
        };
        self.builds.retain(|b| b.id != id);
        self.builds.push(build.clone());
        Ok(build)
    }
}

/// Returns `true` when `url` points directly to a release archive (ignoring query strings).
pub fn is_real_archive_url(url: &str) -> bool {
    let base = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    base.ends_with(".zip") || base.ends_with(".tar.gz") || base.ends_with(".tgz")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn latest_for_prefers_installed_and_real_archives_over_placeholders() {
        let engine = EngineId::new("sunrise");
        let placeholder = GameBuild {
            id: "sunrise:1.4.1".into(),
            engine: engine.clone(),
            version: "1.4.1".into(),
            channel: BuildChannel::Stable,
            installed: false,
            prepared: false,
            extras_enabled: true,
            binary_path: None,
            resources_dir: None,
            download_url: Some("https://github.com/sunrise-org/sunrise/releases".into()),
            sha256: None,
            commit: None,
            published_at: None,
        };
        let real_nightly = GameBuild {
            id: "sunrise:nightly".into(),
            engine: engine.clone(),
            version: "nightly".into(),
            channel: BuildChannel::Nightly,
            installed: false,
            prepared: false,
            extras_enabled: true,
            binary_path: None,
            resources_dir: None,
            download_url: Some("https://github.com/sunrise-org/sunrise/releases/download/nightly/sunrise-linux-x86_64.tar.gz".into()),
            sha256: None,
            commit: None,
            published_at: None,
        };
        let mut catalog = BuildCatalog {
            builds: vec![placeholder.clone(), real_nightly.clone()],
        };
        assert_eq!(
            catalog.latest_for(&engine, BuildChannel::Nightly).unwrap().id,
            "sunrise:nightly"
        );

        let dir = std::env::temp_dir().join(format!("sunrise-build-prio-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_bin = dir.join("sunrise-client");
        std::fs::write(&fake_bin, b"bin").unwrap();

        let installed_stable = GameBuild {
            id: "sunrise:1.4.1".into(),
            engine: engine.clone(),
            version: "1.4.1".into(),
            channel: BuildChannel::Stable,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(fake_bin),
            resources_dir: None,
            download_url: Some("https://github.com/sunrise-org/sunrise/releases/download/v1.4.1/sunrise-linux-x86_64.tar.gz".into()),
            sha256: Some("abc".into()),
            commit: None,
            published_at: None,
        };
        catalog.upsert_builds(vec![installed_stable]);
        let picked = catalog.latest_for(&engine, BuildChannel::Stable).unwrap();
        assert!(picked.installed);
        assert_eq!(picked.id, "sunrise:1.4.1");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_local_build_extracts_zip_and_sets_client_binary_path() {
        let dir = std::env::temp_dir().join(format!("sunrise-import-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("custom-sunrise.zip");
        let bin_name = if cfg!(target_os = "windows") {
            "sunrise-client.exe"
        } else {
            "sunrise-client"
        };
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(bin_name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"mock-client").unwrap();
            zw.finish().unwrap();
        }

        let mut catalog = BuildCatalog::default();
        let build = catalog
            .import_local_build(EngineId::new("sunrise"), &zip_path, &dir)
            .unwrap();
        let resolved = build.binary_path.expect("should set binary_path");
        assert!(resolved.exists());
        assert_ne!(resolved.extension().and_then(|e| e.to_str()), Some("zip"));
        assert!(resolved.file_name().unwrap().to_string_lossy().contains("sunrise-client"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
