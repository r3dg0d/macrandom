use super::Env;
use crate::engine::{self, nm_devices};
use crate::error::Result;
use crate::iface::{Interface, PermanentSource};
use crate::nm::{NetworkBackend, NmDevice};
use crate::state::recovery::{Phase, RecoveryStore};
use serde::Serialize;

#[derive(Serialize)]
pub struct ListJson {
    pub schema_version: u32,
    pub kind: &'static str,
    pub backend: NetworkBackend,
    pub network_manager: bool,
    pub interfaces: Vec<IfaceJson>,
}

#[derive(Serialize)]
pub struct NmJson {
    pub managed: bool,
    pub state: String,
    pub device_type: String,
    pub connection_uuid: Option<String>,
    pub connection_id: Option<String>,
    /// cloned-mac-address of the active connection (`default` when unset),
    /// `None` when there is no active wifi/ethernet connection.
    pub policy: Option<String>,
}

#[derive(Serialize)]
pub struct RecoveryJson {
    pub phase: Phase,
    pub saved_at: String,
    pub updated_at: String,
    pub needs_attention: bool,
    pub applied_mac: Option<String>,
}

#[derive(Serialize)]
pub struct IfaceJson {
    pub name: String,
    pub kind: String,
    pub current_mac: Option<String>,
    pub permanent_mac: Option<String>,
    pub permanent_mac_source: PermanentSource,
    pub operstate: Option<String>,
    pub is_up: bool,
    /// `connected` / `disconnected` / NM state string / `up` / `down`.
    pub connection_status: String,
    pub skipped_by_default: bool,
    pub skip_reason: Option<String>,
    /// Current address has the locally-administered bit (typical of randomized MACs).
    pub locally_administered: Option<bool>,
    /// Current differs from the permanent address (None if permanent unknown).
    pub differs_from_permanent: Option<bool>,
    pub original_mac_saved: bool,
    pub original_mac: Option<String>,
    /// `none` (no record), or the recovery phase.
    pub recovery_status: String,
    pub recovery: Option<RecoveryJson>,
    pub nm: Option<NmJson>,
}

pub fn iface_json(
    i: &Interface,
    store: &RecoveryStore,
    nm: Option<&NmDevice>,
    policy: Option<String>,
) -> IfaceJson {
    let rec = store.find_for(i);
    let connection_status = match nm {
        Some(d) => d.state.clone(),
        None => i
            .operstate
            .clone()
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| if i.is_up { "up".into() } else { "down".into() }),
    };
    IfaceJson {
        name: i.name.clone(),
        kind: i.kind.to_string(),
        current_mac: i.current_mac.map(|m| m.to_string()),
        permanent_mac: i.permanent_mac.map(|m| m.to_string()),
        permanent_mac_source: i.identity.permanent_source,
        operstate: i.operstate.clone(),
        is_up: i.is_up,
        connection_status,
        skipped_by_default: i.skipped_by_default,
        skip_reason: i.skip_reason.clone(),
        locally_administered: i.current_mac.map(|m| m.is_locally_administered()),
        differs_from_permanent: match (i.current_mac, i.permanent_mac) {
            (Some(c), Some(p)) => Some(c != p),
            _ => None,
        },
        original_mac_saved: rec.is_some(),
        original_mac: rec.map(|r| r.original_mac.to_string()),
        recovery_status: rec
            .map(|r| {
                serde_json::to_value(r.phase)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default()
            })
            .unwrap_or_else(|| "none".into()),
        recovery: rec.map(|r| RecoveryJson {
            phase: r.phase,
            saved_at: r.saved_at.to_rfc3339(),
            updated_at: r.updated_at.to_rfc3339(),
            needs_attention: r.phase.needs_attention(),
            applied_mac: r.applied_mac.map(|m| m.to_string()),
        }),
        nm: nm.map(|d| NmJson {
            managed: d.managed(),
            state: d.state.clone(),
            device_type: d.device_type.clone(),
            connection_uuid: d.connection_uuid.clone(),
            connection_id: d.connection_id.clone(),
            policy,
        }),
    }
}

pub fn build_list(env: &Env, show_all: bool) -> Result<ListJson> {
    let ifaces = engine::inventory(env.ops, &env.cfg.extra_skip)?;
    let store =
        RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir).unwrap_or_else(|e| {
            tracing::warn!("{e}");
            RecoveryStore::default()
        });
    let nm = nm_devices(env.ops);
    let networkd = env.ops.networkd_running();
    let interfaces = ifaces
        .iter()
        .filter(|i| show_all || !i.skipped_by_default)
        .map(|i| {
            let dev = nm
                .as_ref()
                .and_then(|d| d.iter().find(|d| d.device == i.name));
            let policy = dev
                .and_then(|d| d.connection_uuid.as_deref())
                .and_then(|u| env.ops.nm_connection(u).ok())
                .filter(|c| c.setting_key().is_some())
                .map(|c| {
                    if c.cloned_mac.is_empty() {
                        "default".to_string()
                    } else {
                        c.cloned_mac
                    }
                });
            iface_json(i, &store, dev, policy)
        })
        .collect();
    Ok(ListJson {
        schema_version: engine::OUTPUT_SCHEMA_VERSION,
        kind: "interfaces",
        backend: NetworkBackend::from_flags(nm.is_some(), networkd),
        network_manager: nm.is_some(),
        interfaces,
    })
}

pub fn cmd_list(env: &Env, show_all: bool) -> Result<()> {
    let json = build_list(env, show_all)?;
    if env.opts.json {
        return env.opts.print_json(&json);
    }
    if json.interfaces.is_empty() {
        env.opts.print_human("No interfaces to show (try --all).");
        return Ok(());
    }
    let mut lines = vec![format!(
        "{:<16} {:<10} {:<18} {:<18} {:<13} {:<10} {}",
        "INTERFACE", "KIND", "CURRENT", "PERMANENT", "STATUS", "POLICY", "NOTES"
    )];
    for i in &json.interfaces {
        let mut notes = vec![];
        if i.skipped_by_default {
            notes.push(i.skip_reason.clone().unwrap_or_else(|| "skipped".into()));
        }
        if i.original_mac_saved {
            notes.push(format!("original saved ({})", i.recovery_status));
        }
        lines.push(format!(
            "{:<16} {:<10} {:<18} {:<18} {:<13} {:<10} {}",
            i.name,
            i.kind,
            i.current_mac.as_deref().unwrap_or("-"),
            i.permanent_mac.as_deref().unwrap_or("-"),
            i.connection_status,
            i.nm.as_ref()
                .and_then(|n| n.policy.as_deref())
                .unwrap_or("-"),
            notes.join("; ")
        ));
    }
    env.opts.emit_multiline(&lines, &json)
}
