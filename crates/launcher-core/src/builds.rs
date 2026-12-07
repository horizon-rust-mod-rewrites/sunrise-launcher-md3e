//! Release channels, installed game builds, and local build imports.

use crate::engine::EngineId;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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
    pub sha256: Option<String>,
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
        self.builds
            .iter()
            .find(|b| &b.engine == engine && b.channel == channel)
            .or_else(|| self.builds.iter().find(|b| &b.engine == engine))
    }

    /// Registers a locally imported client binary or archive as `imported-<date>-<short_sha>`.
    pub fn import_local_build(
        &mut self,
        engine: EngineId,
        source_path: &Path,
        dest_root: &Path,
    ) -> Result<GameBuild> {
        let bytes = std::fs::read(source_path)?;
        let digest = hex::encode_lower(&Sha256::digest(&bytes));
        let short_sha = &digest[..8];
        let date = Utc::now().format("%Y%m%d");
        let version = format!("imported-{date}-{short_sha}");
        let target_dir = dest_root.join("builds").join(engine.as_str()).join(&version);
        std::fs::create_dir_all(&target_dir)?;
        let filename = source_path
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("game-client"));
        let dest_bin = target_dir.join(filename);
        std::fs::copy(source_path, &dest_bin)?;

        let build = GameBuild {
            id: format!("{}:{}", engine.as_str(), version),
            engine,
            version,
            channel: BuildChannel::Imported,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(dest_bin),
            sha256: Some(digest),
            published_at: Some(Utc::now()),
        };
        self.builds.push(build.clone());
        Ok(build)
    }
}

mod hex {
    pub fn encode_lower(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }
}
