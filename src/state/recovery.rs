//! Recovery records: the original address (and original NetworkManager
//! setting) of everything macrandom has changed.
//!
//! Records are written atomically with mode 0600 *before* any change and are
//! keyed by stable device identity (permanent MAC, then bus position, then
//! name) so renamed or re-plugged devices are still matched — and a different
//! device that happens to reuse a name is not.

use crate::error::{MacrandomError, Result};
use crate::iface::{Identity, Interface, PermanentSource};
use crate::mac::MacAddress;
use crate::state::fsutil;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const SCHEMA_VERSION: u32 = 2;
pub const FILE_NAME: &str = "recovery.json";
pub const LEGACY_FILE_NAME: &str = "original_macs.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Original captured; nothing changed yet (or nothing pending).
    Saved,
    /// A change was about to be / being applied. Seen after a crash.
    Applying,
    /// A change was applied and verified by read-back.
    Applied,
    /// A failed change was undone and the original verified.
    RolledBack,
    /// Undoing a failed change could not be verified.
    RollbackFailed,
    Restoring,
    /// The original was restored and verified.
    Restored,
    RestoreFailed,
}

impl Phase {
    /// States that need the user's attention (interrupted or unverified).
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            Phase::Applying | Phase::RollbackFailed | Phase::Restoring | Phase::RestoreFailed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfaceRecord {
    pub key: String,
    /// Last name the device was seen under.
    pub interface: String,
    pub identity: Identity,
    pub original_mac: MacAddress,
    pub saved_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub phase: Phase,
    #[serde(default)]
    pub requested_mac: Option<MacAddress>,
    #[serde(default)]
    pub applied_mac: Option<MacAddress>,
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NmPhase {
    Saved,
    Applied,
    Restored,
    RestoreFailed,
}

/// Original value of a NetworkManager connection property before macrandom
/// modified it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NmRecord {
    pub uuid: String,
    pub connection_id: String,
    pub setting_key: String,
    /// Raw original value; `""` means the property was unset (NM default).
    pub original_value: String,
    #[serde(default)]
    pub applied_value: Option<String>,
    pub phase: NmPhase,
    pub saved_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub operation_id: Option<String>,
    /// Interface record key when the change was made by `randomize --persistent`.
    #[serde(default)]
    pub device_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryStore {
    pub schema_version: u32,
    #[serde(default)]
    pub interfaces: BTreeMap<String, IfaceRecord>,
    #[serde(default)]
    pub nm_connections: BTreeMap<String, NmRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<String>,
}

impl Default for RecoveryStore {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            interfaces: BTreeMap::new(),
            nm_connections: BTreeMap::new(),
            migrated_from: None,
        }
    }
}

/// Shape written by macrandom 0.1.x (`~/.local/share/macrandom/original_macs.json`).
#[derive(Deserialize)]
struct LegacyStore {
    interfaces: BTreeMap<String, LegacyEntry>,
}

#[derive(Deserialize)]
struct LegacyEntry {
    interface: String,
    original_mac: String,
    permanent_mac: Option<String>,
    saved_at: DateTime<Utc>,
    last_randomized_to: Option<String>,
}

pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

pub fn legacy_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LEGACY_FILE_NAME)
}

impl RecoveryStore {
    /// Load the current store, migrating a 0.1.x file in memory if no current
    /// store exists. The legacy file is never modified or deleted.
    pub fn load(state_dir: &Path, legacy_data_dir: &Path) -> Result<Self> {
        let p = path(state_dir);
        if let Some(text) = fsutil::read_regular(&p)? {
            return parse(&text).map_err(|e| {
                MacrandomError::State(format!("{}: {e}; inspect or move it aside", p.display()))
            });
        }
        let lp = legacy_path(legacy_data_dir);
        match fsutil::read_regular(&lp)? {
            Some(text) => {
                let mut s = migrate_legacy(&text).map_err(|e| {
                    MacrandomError::State(format!("cannot migrate {}: {e}", lp.display()))
                })?;
                s.migrated_from = Some(lp.display().to_string());
                Ok(s)
            }
            None => Ok(Self::default()),
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self)?;
        fsutil::write_atomic_private(&path(state_dir), &data)
    }

    /// Find the record for a live interface by identity.
    pub fn find_for(&self, iface: &Interface) -> Option<&IfaceRecord> {
        self.find_key_for(iface)
            .and_then(|k| self.interfaces.get(&k))
    }

    pub fn find_key_for(&self, iface: &Interface) -> Option<String> {
        let live = &iface.identity;
        if let Some(p) = live.permanent_mac {
            if let Some(r) = self
                .interfaces
                .values()
                .find(|r| r.identity.permanent_mac == Some(p))
            {
                return Some(r.key.clone());
            }
        }
        let compatible = |r: &IfaceRecord| match (r.identity.permanent_mac, live.permanent_mac) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        if let Some(b) = &live.bus_id {
            if let Some(r) = self
                .interfaces
                .values()
                .find(|r| r.identity.bus_id.as_deref() == Some(b) && compatible(r))
            {
                return Some(r.key.clone());
            }
        }
        self.interfaces
            .values()
            .find(|r| r.interface == iface.name && r.identity.bus_id.is_none() && compatible(r))
            .map(|r| r.key.clone())
    }

    /// Record the original for `iface` unless one is already stored (the
    /// first original wins). Returns the record key.
    pub fn remember(&mut self, iface: &Interface, current: MacAddress, op_id: &str) -> String {
        let now = Utc::now();
        if let Some(key) = self.find_key_for(iface) {
            let r = self.interfaces.get_mut(&key).expect("found");
            r.interface = iface.name.clone();
            if r.identity.permanent_source == PermanentSource::Legacy
                && iface.identity.permanent_source != PermanentSource::Unknown
            {
                r.identity = iface.identity.clone();
            }
            if r.identity.bus_id.is_none() {
                r.identity.bus_id = iface.identity.bus_id.clone();
            }
            r.operation_id = Some(op_id.to_string());
            r.updated_at = now;
            r.errors.clear();
            return key;
        }
        let key = iface.key();
        self.interfaces.insert(
            key.clone(),
            IfaceRecord {
                key: key.clone(),
                interface: iface.name.clone(),
                identity: iface.identity.clone(),
                original_mac: current,
                saved_at: now,
                updated_at: now,
                phase: Phase::Saved,
                requested_mac: None,
                applied_mac: None,
                operation_id: Some(op_id.to_string()),
                errors: vec![],
            },
        );
        key
    }

    pub fn set_phase(&mut self, key: &str, phase: Phase) {
        if let Some(r) = self.interfaces.get_mut(key) {
            r.phase = phase;
            r.updated_at = Utc::now();
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut IfaceRecord> {
        self.interfaces.get_mut(key)
    }

    /// Record a connection's original property value (first original wins).
    pub fn remember_nm(
        &mut self,
        conn: &crate::nm::NmConnection,
        key: &str,
        op_id: &str,
        device_key: Option<&str>,
    ) {
        let now = Utc::now();
        let e = self
            .nm_connections
            .entry(conn.uuid.clone())
            .or_insert_with(|| NmRecord {
                uuid: conn.uuid.clone(),
                connection_id: conn.id.clone(),
                setting_key: key.to_string(),
                original_value: conn.cloned_mac.clone(),
                applied_value: None,
                phase: NmPhase::Saved,
                saved_at: now,
                updated_at: now,
                operation_id: None,
                device_key: None,
            });
        if e.phase == NmPhase::Restored {
            // A previous change was fully undone; the live value is the new original.
            e.original_value = conn.cloned_mac.clone();
            e.saved_at = now;
        }
        e.connection_id = conn.id.clone();
        if device_key.is_some() {
            e.device_key = device_key.map(str::to_string);
        }
        e.phase = NmPhase::Saved;
        e.operation_id = Some(op_id.to_string());
        e.updated_at = now;
    }

    pub fn needs_attention(&self) -> Vec<&IfaceRecord> {
        self.interfaces
            .values()
            .filter(|r| r.phase.needs_attention())
            .collect()
    }
}

pub fn parse(text: &str) -> std::result::Result<RecoveryStore, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match v.get("schema_version").and_then(|x| x.as_u64()) {
        Some(n) if n == u64::from(SCHEMA_VERSION) => {
            serde_json::from_value(v).map_err(|e| e.to_string())
        }
        Some(n) => Err(format!(
            "schema_version {n} is not supported (this macrandom understands {SCHEMA_VERSION})"
        )),
        None => migrate_legacy(text),
    }
}

/// Convert a 0.1.x store. Its `permanent_mac` may have been a fallback copy of
/// the current address, so it is kept but marked `legacy` (unverified).
pub fn migrate_legacy(text: &str) -> std::result::Result<RecoveryStore, String> {
    let legacy: LegacyStore = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut store = RecoveryStore::default();
    for (_, e) in legacy.interfaces {
        let original = MacAddress::from_str(&e.original_mac).map_err(|e| e.to_string())?;
        let perm = e
            .permanent_mac
            .as_deref()
            .and_then(|p| MacAddress::from_str(p).ok());
        let identity = Identity {
            permanent_mac: perm,
            permanent_source: if perm.is_some() {
                PermanentSource::Legacy
            } else {
                PermanentSource::Unknown
            },
            bus_id: None,
        };
        let applied = e
            .last_randomized_to
            .as_deref()
            .and_then(|m| MacAddress::from_str(m).ok());
        let key = identity.key(&e.interface);
        store.interfaces.insert(
            key.clone(),
            IfaceRecord {
                key,
                interface: e.interface,
                identity,
                original_mac: original,
                saved_at: e.saved_at,
                updated_at: e.saved_at,
                phase: if applied.is_some() {
                    Phase::Applied
                } else {
                    Phase::Saved
                },
                requested_mac: applied,
                applied_mac: applied,
                operation_id: None,
                errors: vec![],
            },
        );
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::InterfaceKind;

    pub(crate) fn iface(name: &str, perm: Option<u8>, bus: Option<&str>) -> Interface {
        let permanent_mac = perm.map(|n| MacAddress::new([2, 0, 0, 0, 1, n]));
        Interface {
            name: name.into(),
            kind: InterfaceKind::Wifi,
            current_mac: Some(MacAddress::new([2, 0, 0, 0, 0, 1])),
            permanent_mac,
            identity: Identity {
                permanent_mac,
                permanent_source: if perm.is_some() {
                    PermanentSource::IpPermaddr
                } else {
                    PermanentSource::Unknown
                },
                bus_id: bus.map(str::to_string),
            },
            operstate: Some("UP".into()),
            is_up: true,
            skipped_by_default: false,
            skip_reason: None,
        }
    }

    #[test]
    fn rename_is_matched_by_permanent_mac() {
        let mut s = RecoveryStore::default();
        let a = iface("wlan0", Some(1), None);
        let k = s.remember(&a, a.current_mac.unwrap(), "op1");
        let renamed = iface("wlp3s0", Some(1), None);
        assert_eq!(s.find_key_for(&renamed), Some(k.clone()));
        // Remembering again keeps the first original, updates the name.
        s.remember(&renamed, MacAddress::new([2, 9, 9, 9, 9, 9]), "op2");
        assert_eq!(s.interfaces[&k].interface, "wlp3s0");
        assert_eq!(s.interfaces[&k].original_mac, a.current_mac.unwrap());
    }

    #[test]
    fn different_device_with_same_name_is_not_matched() {
        let mut s = RecoveryStore::default();
        let a = iface("enx0", Some(1), None);
        s.remember(&a, a.current_mac.unwrap(), "op");
        let other = iface("enx0", Some(2), None);
        assert_eq!(s.find_key_for(&other), None);
        let unknown = iface("enx0", None, None);
        assert!(s.find_key_for(&unknown).is_some());
    }

    #[test]
    fn bus_identity_survives_rename() {
        let mut s = RecoveryStore::default();
        let a = iface("eth0", None, Some("pci:0000:01:00.0"));
        s.remember(&a, a.current_mac.unwrap(), "op");
        assert!(s
            .find_key_for(&iface("enp1s0", None, Some("pci:0000:01:00.0")))
            .is_some());
        assert!(s
            .find_key_for(&iface("eth0", None, Some("pci:0000:02:00.0")))
            .is_none());
    }

    #[test]
    fn migrates_legacy_file_and_refuses_newer() {
        let legacy = r#"{"interfaces":{"wlan0":{"interface":"wlan0","original_mac":"02:00:00:00:00:01",
            "permanent_mac":"02:00:00:00:00:01","saved_at":"2026-01-01T00:00:00Z",
            "last_randomized_to":"02:00:00:00:00:99"}}}"#;
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("data")).unwrap();
        std::fs::write(d.path().join("data").join(LEGACY_FILE_NAME), legacy).unwrap();
        let s = RecoveryStore::load(&d.path().join("state"), &d.path().join("data")).unwrap();
        assert!(s.migrated_from.is_some());
        let r = s.interfaces.values().next().unwrap();
        assert_eq!(r.phase, Phase::Applied);
        assert_eq!(r.identity.permanent_source, PermanentSource::Legacy);
        assert_eq!(r.original_mac.to_string(), "02:00:00:00:00:01");
        // Saving writes the v2 file; legacy is untouched.
        s.save(&d.path().join("state")).unwrap();
        let again = RecoveryStore::load(&d.path().join("state"), &d.path().join("data")).unwrap();
        assert!(again.migrated_from.is_some());
        assert_eq!(again.schema_version, SCHEMA_VERSION);
        assert!(d.path().join("data").join(LEGACY_FILE_NAME).exists());
        assert!(parse(r#"{"schema_version":3}"#).is_err());
    }
}
