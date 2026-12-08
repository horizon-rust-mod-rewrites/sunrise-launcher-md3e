//! Local-only offline player profiles.
//!
//! By design, this launcher contains **zero** Microsoft OAuth, Azure MSA,
//! Xbox Live, or Mojang authentication code.

use anyhow::Result;
use md5::{Digest, Md5};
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
    let digest: [u8; 16] = Md5::digest(seed.as_bytes()).into();
    uuid::Builder::from_md5_bytes(digest).into_uuid()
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
        let raw = username.into();
        let trimmed = raw.trim();
        let clean_name = if trimmed.is_empty() {
            "Player"
        } else {
            trimmed
        };
        let candidate_id = offline_uuid_for(clean_name).to_string();
        if let Some(existing) = self
            .profiles
            .iter()
            .find(|p| p.id == candidate_id || p.username.eq_ignore_ascii_case(clean_name))
        {
            self.active_profile_id = Some(existing.id.clone());
            return existing.clone();
        }
        let profile = LocalProfile::new(clean_name);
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

    pub fn rename_profile(&mut self, id: &str, new_name: &str) -> Result<LocalProfile> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Username cannot be empty");
        }
        let new_uuid = offline_uuid_for(trimmed);
        let new_id = new_uuid.to_string();
        if self
            .profiles
            .iter()
            .any(|p| p.id != id && (p.id == new_id || p.username.eq_ignore_ascii_case(trimmed)))
        {
            anyhow::bail!("A profile named '{trimmed}' already exists");
        }
        let prof = self
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| anyhow::anyhow!("Profile not found: {id}"))?;
        prof.username = trimmed.to_string();
        prof.offline_uuid = new_uuid;
        prof.id = new_id.clone();
        let cloned = prof.clone();
        if self.active_profile_id.as_deref() == Some(id) {
            self.active_profile_id = Some(new_id);
        }
        Ok(cloned)
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        if self.profiles.len() <= 1 {
            anyhow::bail!("Cannot delete the last remaining local profile");
        }
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        if self.profiles.len() == before {
            anyhow::bail!("Profile not found: {id}");
        }
        if self.active_profile_id.as_deref() == Some(id) {
            self.active_profile_id = self.profiles.first().map(|p| p.id.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_is_deterministic_and_matches_vanilla() {
        assert_eq!(offline_uuid_for("Steve"), offline_uuid_for("Steve"));
        assert_ne!(offline_uuid_for("Steve"), offline_uuid_for("Alex"));
        assert_eq!(
            offline_uuid_for("Steve"),
            Uuid::parse_str("5627dd98-e6be-3c21-b8a8-e92344183641").unwrap()
        );
    }

    #[test]
    fn add_profile_trims_and_deduplicates() {
        let mut store = ProfileStore::default();
        let p1 = store.add_profile("  Steve  ");
        assert_eq!(p1.username, "Steve");
        let p2 = store.add_profile("steve");
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(p2.id, p1.id);
        let p3 = store.add_profile("   ");
        assert_eq!(p3.username, "Player");
        assert_eq!(store.profiles.len(), 2);
    }
}
