//! Configuration, XDG paths and user-managed interface profiles.

use crate::error::{MacrandomError, Result};
use crate::mac::RandomizeMode;
use crate::state::fsutil;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

/// Current config schema. Files without `schema_version` are treated as 1.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "one")]
    pub schema_version: u32,
    /// Default randomization mode.
    #[serde(default)]
    pub mode: RandomizeMode,
    /// Also write the generated address into the NetworkManager connection's
    /// `cloned-mac-address` (only with `--persistent` before 0.2.0 it was on
    /// by default; now off unless set here or passed on the command line).
    #[serde(default)]
    pub persistent_nm: bool,
    /// Extra interface name prefixes to always skip.
    #[serde(default)]
    pub extra_skip: Vec<String>,
    /// Optional argv prefix used only for privileged `ip link set` calls,
    /// e.g. `["sudo", "-n"]`. Empty: run `ip` directly.
    #[serde(default)]
    pub privilege_helper: Vec<String>,
    /// Timeout for a single external command.
    #[serde(default = "default_cmd_timeout")]
    pub command_timeout_secs: u64,
    /// Delay before reading back a changed address (drivers and NM may act
    /// asynchronously).
    #[serde(default = "default_settle")]
    pub verify_settle_ms: u64,
    /// How long to wait for NetworkManager to re-activate a connection that
    /// was active before a runtime change. 0 disables the check.
    #[serde(default = "default_reconnect")]
    pub reconnect_timeout_secs: u64,
    /// Operation history retention (entries). 0 disables history.
    #[serde(default = "default_hist_entries")]
    pub history_max_entries: usize,
    /// Operation history retention (days).
    #[serde(default = "default_hist_days")]
    pub history_max_age_days: i64,
    /// Store MAC addresses in history entries (off by default).
    #[serde(default)]
    pub history_record_macs: bool,
}

fn one() -> u32 {
    1
}
fn default_cmd_timeout() -> u64 {
    15
}
fn default_settle() -> u64 {
    1000
}
fn default_reconnect() -> u64 {
    30
}
fn default_hist_entries() -> usize {
    200
}
fn default_hist_days() -> i64 {
    90
}

impl Default for Config {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults deserialize")
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(text) = fsutil::read_regular(path)? else {
            debug!("no config at {}, using defaults", path.display());
            return Ok(Self::default());
        };
        let cfg: Config = serde_json::from_str(&text)
            .map_err(|e| MacrandomError::Config(format!("{}: {e}", path.display())))?;
        if cfg.schema_version > CONFIG_SCHEMA_VERSION {
            return Err(MacrandomError::Config(format!(
                "{} has schema_version {} but this macrandom understands {}",
                path.display(),
                cfg.schema_version,
                CONFIG_SCHEMA_VERSION
            )));
        }
        if cfg.command_timeout_secs == 0 || cfg.command_timeout_secs > 300 {
            return Err(MacrandomError::Config(
                "command_timeout_secs must be between 1 and 300".into(),
            ));
        }
        if cfg.verify_settle_ms > 30_000 || cfg.reconnect_timeout_secs > 600 {
            return Err(MacrandomError::Config(
                "verify_settle_ms must be <= 30000 and reconnect_timeout_secs <= 600".into(),
            ));
        }
        if cfg.privilege_helper.iter().any(|a| a.is_empty()) {
            return Err(MacrandomError::Config(
                "privilege_helper entries must not be empty".into(),
            ));
        }
        Ok(cfg)
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    /// Pre-0.2.0 location of `original_macs.json` (read for migration only).
    pub data_dir: PathBuf,
    /// Recovery records, history and the operation lock.
    pub state_dir: PathBuf,
    pub config_file: PathBuf,
}

impl Paths {
    pub fn xdg() -> Result<Self> {
        let need = |d: Option<PathBuf>, what: &str| {
            d.map(|p| p.join("macrandom"))
                .ok_or_else(|| MacrandomError::Config(format!("no XDG {what} dir")))
        };
        let config_dir = need(dirs::config_dir(), "config")?;
        let cache_dir = need(dirs::cache_dir(), "cache")?;
        let data_dir = need(dirs::data_local_dir(), "data")?;
        let state_dir = need(dirs::state_dir(), "state")?;
        let config_file = config_dir.join("config.json");
        Ok(Self {
            config_dir,
            cache_dir,
            data_dir,
            state_dir,
            config_file,
        })
    }

    /// Paths rooted in one directory (tests).
    pub fn under(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            data_dir: root.join("data"),
            state_dir: root.join("state"),
            config_file: root.join("config/config.json"),
        }
    }

    pub fn lock_file(&self) -> PathBuf {
        self.state_dir.join("operation.lock")
    }

    pub fn profiles_file(&self) -> PathBuf {
        self.config_dir.join("profiles.json")
    }
}

// ---------------------------------------------------------------------------
// Profiles

pub const PROFILES_SCHEMA_VERSION: u32 = 1;

/// What a profile does when applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileAction {
    /// Runtime randomization of one interface (`randomize`).
    Runtime { mode: RandomizeMode },
    /// NetworkManager `cloned-mac-address` policy on one connection (`policy set`).
    NmPolicy { policy: crate::nm::MacPolicy },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    /// Interface name (runtime profiles) — matched against the live name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// NetworkManager connection UUID or name (policy profiles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// Marked as a trusted network (informational; trusted profiles use the
    /// NM `stable` policy).
    #[serde(default)]
    pub trusted: bool,
    pub action: ProfileAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileStore {
    pub schema_version: u32,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            schema_version: PROFILES_SCHEMA_VERSION,
            profiles: Vec::new(),
        }
    }
}

pub fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl ProfileStore {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(text) = fsutil::read_regular(path)? else {
            return Ok(Self::default());
        };
        let v: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| MacrandomError::Config(format!("{}: {e}", path.display())))?;
        match v.get("schema_version").and_then(|x| x.as_u64()) {
            Some(1) => serde_json::from_value(v)
                .map_err(|e| MacrandomError::Config(format!("{}: {e}", path.display()))),
            Some(n) => Err(MacrandomError::Config(format!(
                "{} has schema_version {n}; this macrandom understands {PROFILES_SCHEMA_VERSION}",
                path.display()
            ))),
            None => Err(MacrandomError::Config(format!(
                "{} has no schema_version",
                path.display()
            ))),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self)?;
        fsutil::write_atomic_private(path, &data)
    }

    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    pub fn upsert(&mut self, profile: Profile) -> Result<()> {
        if !valid_profile_name(&profile.name) {
            return Err(MacrandomError::Config(format!(
                "invalid profile name '{}' (use 1-64 of A-Z a-z 0-9 - _ .)",
                profile.name
            )));
        }
        match (&profile.action, &profile.interface, &profile.connection) {
            (ProfileAction::Runtime { .. }, Some(_), _) => {}
            (ProfileAction::NmPolicy { .. }, _, Some(_)) => {}
            (ProfileAction::Runtime { .. }, None, _) => {
                return Err(MacrandomError::Config(
                    "a runtime profile needs --interface".into(),
                ))
            }
            (ProfileAction::NmPolicy { .. }, _, None) => {
                return Err(MacrandomError::Config(
                    "an NM policy profile needs --connection".into(),
                ))
            }
        }
        self.profiles.retain(|p| p.name != profile.name);
        self.profiles.push(profile);
        self.profiles.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.name != name);
        before != self.profiles.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_legacy_config() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(
            &p,
            r#"{"mode":"fully_random","persistent_nm":true,"extra_skip":["x"]}"#,
        )
        .unwrap();
        let c = Config::load(&p).unwrap();
        assert!(c.persistent_nm);
        assert_eq!(c.schema_version, 1);
        assert_eq!(c.history_max_entries, 200);
        assert!(!Config::default().persistent_nm);
    }

    #[test]
    fn rejects_newer_and_bad_values() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"schema_version":9}"#).unwrap();
        assert!(Config::load(&p).is_err());
        std::fs::write(&p, r#"{"command_timeout_secs":0}"#).unwrap();
        assert!(Config::load(&p).is_err());
        std::fs::write(&p, r#"{"typo_key":1}"#).unwrap();
        assert!(Config::load(&p).is_err());
    }

    #[test]
    fn profiles_roundtrip_and_validation() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("cfg/profiles.json");
        let mut s = ProfileStore::default();
        s.upsert(Profile {
            name: "home".into(),
            interface: None,
            connection: Some("uuid-1".into()),
            trusted: true,
            action: ProfileAction::NmPolicy {
                policy: crate::nm::MacPolicy::Stable,
            },
            note: None,
        })
        .unwrap();
        assert!(s
            .upsert(Profile {
                name: "bad name".into(),
                interface: Some("x".into()),
                connection: None,
                trusted: false,
                action: ProfileAction::Runtime {
                    mode: RandomizeMode::FullyRandom
                },
                note: None,
            })
            .is_err());
        s.save(&p).unwrap();
        let back = ProfileStore::load(&p).unwrap();
        assert_eq!(back.profiles, s.profiles);
        assert!(s.remove("home"));
    }
}
