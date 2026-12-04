//! Operation history (`$XDG_STATE_HOME/macrandom/history.json`) with
//! count and age retention. MAC addresses are omitted unless the
//! `history_record_macs` config key is set.

use crate::error::{MacrandomError, Result};
use crate::state::fsutil;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub interface: Option<String>,
    pub connection: Option<String>,
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub operation_id: String,
    pub at: DateTime<Utc>,
    pub operation: String,
    pub outcome: String,
    pub items: Vec<HistoryItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct History {
    pub schema_version: u32,
    #[serde(default)]
    pub entries: Vec<HistoryEntry>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            entries: vec![],
        }
    }
}

pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("history.json")
}

impl History {
    pub fn load(state_dir: &Path) -> Result<Self> {
        let p = path(state_dir);
        let Some(text) = fsutil::read_regular(&p)? else {
            return Ok(Self::default());
        };
        let v: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| MacrandomError::State(format!("{}: {e}", p.display())))?;
        match v.get("schema_version").and_then(|x| x.as_u64()) {
            Some(1) => serde_json::from_value(v)
                .map_err(|e| MacrandomError::State(format!("{}: {e}", p.display()))),
            other => Err(MacrandomError::State(format!(
                "{}: unsupported schema_version {other:?}",
                p.display()
            ))),
        }
    }

    pub fn prune(&mut self, max_entries: usize, max_age_days: i64, now: DateTime<Utc>) {
        let cutoff = now - Duration::days(max_age_days.max(0));
        self.entries.retain(|e| e.at >= cutoff);
        if self.entries.len() > max_entries {
            let drop = self.entries.len() - max_entries;
            self.entries.drain(..drop);
        }
    }

    /// Append an entry and apply retention. `max_entries == 0` disables
    /// history (and clears any existing file contents).
    pub fn append(
        state_dir: &Path,
        entry: HistoryEntry,
        max_entries: usize,
        max_age_days: i64,
    ) -> Result<()> {
        let mut h = Self::load(state_dir).unwrap_or_default();
        if max_entries > 0 {
            h.entries.push(entry);
        }
        h.prune(max_entries, max_age_days, Utc::now());
        if max_entries == 0 && h.entries.is_empty() && !path(state_dir).exists() {
            return Ok(());
        }
        fsutil::write_atomic_private(&path(state_dir), &serde_json::to_vec_pretty(&h)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, at: DateTime<Utc>) -> HistoryEntry {
        HistoryEntry {
            operation_id: id.into(),
            at,
            operation: "randomize".into(),
            outcome: "succeeded".into(),
            items: vec![],
            message: None,
        }
    }

    #[test]
    fn retention_by_count_and_age() {
        let now = Utc::now();
        let mut h = History::default();
        h.entries.push(entry("old", now - Duration::days(100)));
        for i in 0..5 {
            h.entries.push(entry(&format!("e{i}"), now));
        }
        h.prune(3, 90, now);
        let ids: Vec<_> = h.entries.iter().map(|e| e.operation_id.as_str()).collect();
        assert_eq!(ids, vec!["e2", "e3", "e4"]);
    }

    #[test]
    fn append_writes_private_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        History::append(d.path(), entry("a", Utc::now()), 10, 90).unwrap();
        History::append(d.path(), entry("b", Utc::now()), 1, 90).unwrap();
        let h = History::load(d.path()).unwrap();
        assert_eq!(h.entries.len(), 1);
        assert_eq!(h.entries[0].operation_id, "b");
        let mode = std::fs::metadata(path(d.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
