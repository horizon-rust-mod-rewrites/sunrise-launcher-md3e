//! Local-only offline player profiles.
//!
//! By design, this launcher contains **zero** Microsoft OAuth, Azure MSA,
//! Xbox Live, or Mojang authentication code.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArmModel {
    #[default]
    Classic,
    Slim,
}

impl ArmModel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic (Wide)",
            Self::Slim => "Slim",
        }
    }
}

/// A local offline player profile with a deterministic Minecraft-compatible offline UUID.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalProfile {
    pub id: String,
    pub username: String,
    pub offline_uuid: Uuid,
    pub arm_model: ArmModel,
    pub active_skin: Option<PathBuf>,
    pub active_cape: Option<String>,
}

impl LocalProfile {
    /// Creates a local profile using the standard Minecraft offline UUID v3 derivation
    /// (`OfflinePlayer:<username>`).
    pub fn new(username: impl Into<String>) -> Self {
        let username = username.into();
        let offline_uuid = offline_uuid_for(&username);
        Self {
            id: offline_uuid.to_string(),
            username,
            offline_uuid,
            arm_model: ArmModel::Classic,
            active_skin: None,
            active_cape: None,
        }
    }
}

/// Deterministic offline UUID matching vanilla's `UUID.nameUUIDFromBytes("OfflinePlayer:" + name)`.
pub fn offline_uuid_for(username: &str) -> Uuid {
    let seed = format!("OfflinePlayer:{username}");
    Uuid::new_v3(&Uuid::NAMESPACE_OID, seed.as_bytes())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProfileStore {
    pub active_profile_id: Option<String>,
    pub profiles: Vec<LocalProfile>,
}

impl ProfileStore {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            let default_profile = LocalProfile::new("Player");
            return Ok(Self {
                active_profile_id: Some(default_profile.id.clone()),
                profiles: vec![default_profile],
            });
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn active(&self) -> Option<&LocalProfile> {
        self.active_profile_id
            .as_deref()
            .and_then(|id| self.profiles.iter().find(|p| p.id == id))
            .or_else(|| self.profiles.first())
    }

    pub fn add_profile(&mut self, username: impl Into<String>) -> LocalProfile {
        let profile = LocalProfile::new(username);
        self.active_profile_id = Some(profile.id.clone());
        self.profiles.push(profile.clone());
        profile
    }

    pub fn select(&mut self, id_or_name: &str) -> bool {
        if let Some(p) = self
            .profiles
            .iter()
            .find(|p| p.id == id_or_name || p.username.eq_ignore_ascii_case(id_or_name))
        {
            self.active_profile_id = Some(p.id.clone());
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_is_deterministic() {
        assert_eq!(offline_uuid_for("Steve"), offline_uuid_for("Steve"));
        assert_ne!(offline_uuid_for("Steve"), offline_uuid_for("Alex"));
    }
}
