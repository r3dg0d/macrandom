use super::Env;
use crate::classify::InterfaceKind;
use crate::engine::{self, nm_devices};
use crate::error::Result;
use crate::iface::PermanentSource;
use crate::nm::NetworkBackend;
use crate::report::{Check, Confidence, Finding, Operation, ReportError, Severity, Status, SCHEMA};
use crate::state::recovery::RecoveryStore;
use chrono::Utc;
use serde::Serialize;
use std::time::Instant;

#[derive(Serialize)]
struct PathsJson {
    config_dir: String,
    cache_dir: String,
    data_dir: String,
    state_dir: String,
    config_file: String,
}

#[derive(Serialize)]
struct SavedJson {
    interface: String,
    saved_at: String,
    phase: crate::state::recovery::Phase,
    needs_attention: bool,
    identity: &'static str,
    device_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_randomized_to: Option<String>,
}

/// `privsec.report/v1` plus macrandom's legacy top-level keys
/// (`backend`, `saved_originals`, ...), which v1 allows as additive fields.
#[derive(Serialize)]
struct StatusReport {
    schema: &'static str,
    tool: &'static str,
    version: &'static str,
    operation: Operation,
    state: &'static str,
    checks: Vec<Check>,
    findings: Vec<Finding>,
    limitations: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<ReportError>,
    backend: NetworkBackend,
    network_manager: bool,
    systemd_networkd: bool,
    paths: PathsJson,
    saved_originals: Vec<SavedJson>,
    nm_settings_saved: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    migrated_from: Option<String>,
    macs_redacted: bool,
}

fn ms(t: Instant) -> u64 {
    t.elapsed().as_millis() as u64
}

pub fn cmd_status(env: &Env, show_macs: bool) -> Result<()> {
    let started_at = Utc::now();
    let t0 = Instant::now();
    let mut findings = vec![];
    let mut checks = vec![];
    let mut errors = vec![];

    // Backend
    let t = Instant::now();
    let nm = nm_devices(env.ops);
    let networkd = env.ops.networkd_running();
    let backend = NetworkBackend::from_flags(nm.is_some(), networkd);
    let before = findings.len();
    findings.push(
        Finding::new(
            "mac.backend",
            "backend",
            "Network management backend",
            Severity::Informational,
            Status::Observed,
            Confidence::Medium,
        )
        .evidence(
            "nmcli general / systemctl is-active systemd-networkd",
            format!(
                "NetworkManager running: {}; systemd-networkd active: {networkd}",
                nm.is_some()
            ),
        )
        .limitation("Other network managers (connman, iwd standalone, netctl) are not detected."),
    );
    if networkd {
        findings.push(
            Finding::new(
                "mac.networkd.persistence",
                "backend",
                "systemd-networkd MAC persistence is not managed by macrandom",
                Severity::Informational,
                Status::Observed,
                Confidence::High,
            )
            .limitation("Runtime changes work; persistence needs a .link file with MACAddressPolicy= (see docs/systemd-networkd.md).")
            .hint("See docs/systemd-networkd.md"),
        );
    }
    checks.push(Check {
        name: "backend".into(),
        state: "completed".into(),
        duration_ms: ms(t),
        findings: findings.len() - before,
        error: None,
    });

    // Recovery state
    let t = Instant::now();
    let before = findings.len();
    let store = match RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir) {
        Ok(s) => Some(s),
        Err(e) => {
            findings.push(
                Finding::new(
                    "mac.recovery.unreadable",
                    "recovery",
                    "Recovery records could not be read",
                    Severity::ConfigurationIssue,
                    Status::Unavailable,
                    Confidence::High,
                )
                .evidence("recovery.json", e.to_string())
                .hint("Inspect the state file; macrandom will not change interfaces until it can read it."),
            );
            errors.push(ReportError {
                code: e.code().into(),
                message: e.to_string(),
            });
            None
        }
    };
    if let Some(s) = &store {
        let attention = s.needs_attention();
        if attention.is_empty() {
            findings.push(
                Finding::new(
                    "mac.recovery.clean",
                    "recovery",
                    "No interrupted or unverified MAC operations",
                    Severity::Informational,
                    Status::Observed,
                    Confidence::High,
                )
                .evidence(
                    "recovery.json",
                    format!("{} interface record(s) saved", s.interfaces.len()),
                ),
            );
        } else {
            let names: Vec<_> = attention.iter().map(|r| r.interface.clone()).collect();
            findings.push(
                Finding::new(
                    "mac.recovery.pending",
                    "recovery",
                    "A MAC operation was interrupted or could not be verified",
                    Severity::AttentionRecommended,
                    Status::Observed,
                    Confidence::High,
                )
                .evidence("recovery.json", format!("interfaces: {}", names.join(", ")))
                .hint("macrandom restore <interface>"),
            );
        }
    }
    checks.push(Check {
        name: "recovery".into(),
        state: if store.is_some() {
            "completed"
        } else {
            "failed"
        }
        .into(),
        duration_ms: ms(t),
        findings: findings.len() - before,
        error: None,
    });

    // Interfaces
    let t = Instant::now();
    let before = findings.len();
    let inv = engine::inventory(env.ops, &env.cfg.extra_skip);
    let mut present_keys = vec![];
    let inv_state = match &inv {
        Ok(list) => {
            for i in list.iter().filter(|i| {
                !i.skipped_by_default
                    && matches!(i.kind, InterfaceKind::Wifi | InterfaceKind::Ethernet)
            }) {
                if let Some(s) = &store {
                    if let Some(k) = s.find_key_for(i) {
                        present_keys.push(k);
                    }
                }
                let Some(cur) = i.current_mac else { continue };
                let id = format!("mac.iface.{}.address", i.name);
                let f = match i.permanent_mac {
                    Some(p) if p == cur => Finding::new(
                        id,
                        "interfaces",
                        format!("{} uses its permanent hardware address", i.name),
                        Severity::AttentionRecommended,
                        Status::Observed,
                        Confidence::High,
                    )
                    .evidence(
                        match i.identity.permanent_source {
                            PermanentSource::Ethtool => "ethtool -P",
                            PermanentSource::SysfsAssignType => "/sys/class/net/*/addr_assign_type",
                            _ => "ip -j -d link show",
                        },
                        "current address equals the permanent address",
                    )
                    .limitation("A stable hardware address lets networks recognise this device across visits.")
                    .hint(format!("macrandom policy set random --device {}  (or stable for trusted networks)", i.name)),
                    Some(_) => Finding::new(
                        id,
                        "interfaces",
                        format!("{} uses an address different from its permanent one", i.name),
                        Severity::Informational,
                        Status::Observed,
                        Confidence::High,
                    )
                    .evidence(
                        "ip -j -d link show",
                        format!(
                            "current differs from permanent; locally administered: {}",
                            cur.is_locally_administered()
                        ),
                    ),
                    None => Finding::new(
                        id,
                        "interfaces",
                        format!("{}: permanent address unknown", i.name),
                        Severity::Informational,
                        Status::Unverified,
                        Confidence::Low,
                    )
                    .evidence(
                        "ip -j -d link show",
                        format!(
                            "permanent address not reported; current is locally administered: {}",
                            cur.is_locally_administered()
                        ),
                    )
                    .limitation("Without the permanent address macrandom cannot tell whether the hardware address is in use."),
                };
                findings.push(f);
                if let Some(dev) = nm
                    .as_ref()
                    .and_then(|d| d.iter().find(|d| d.device == i.name))
                {
                    if let Some(c) = dev
                        .connection_uuid
                        .as_deref()
                        .and_then(|u| env.ops.nm_connection(u).ok())
                        .filter(|c| c.setting_key().is_some())
                    {
                        let pol = if c.cloned_mac.is_empty() {
                            "default".to_string()
                        } else {
                            c.cloned_mac.clone()
                        };
                        let (sev, status, conf, title) = match pol.as_str() {
                            "random" | "stable" | "stable-ssid" => (
                                Severity::Informational,
                                Status::Observed,
                                Confidence::High,
                                format!("{}: active connection uses the '{pol}' MAC policy", i.name),
                            ),
                            "default" => (
                                Severity::Informational,
                                Status::Unverified,
                                Confidence::Medium,
                                format!("{}: active connection uses NetworkManager's default MAC policy", i.name),
                            ),
                            _ => (
                                Severity::AttentionRecommended,
                                Status::Observed,
                                Confidence::High,
                                format!("{}: active connection uses the '{pol}' MAC policy", i.name),
                            ),
                        };
                        let mut f = Finding::new(
                            format!("mac.nm.{}.policy", i.name),
                            "interfaces",
                            title,
                            sev,
                            status,
                            conf,
                        )
                        .evidence("nmcli connection show", format!("cloned-mac-address={pol}"));
                        if pol == "default" {
                            f = f.limitation("The effective default comes from NetworkManager.conf, which macrandom does not read.");
                        }
                        findings.push(f);
                    }
                }
            }
            "completed"
        }
        Err(e) => {
            findings.push(
                Finding::new(
                    "mac.inventory.unavailable",
                    "interfaces",
                    "Interfaces could not be listed",
                    Severity::Informational,
                    Status::Unavailable,
                    Confidence::High,
                )
                .evidence("ip -j -d link show", e.to_string()),
            );
            errors.push(ReportError {
                code: e.code().into(),
                message: e.to_string(),
            });
            "failed"
        }
    };
    checks.push(Check {
        name: "interfaces".into(),
        state: inv_state.into(),
        duration_ms: ms(t),
        findings: findings.len() - before,
        error: inv.as_ref().err().map(|e| e.to_string()),
    });

    let saved_originals = store
        .as_ref()
        .map(|s| {
            s.interfaces
                .values()
                .map(|r| SavedJson {
                    interface: r.interface.clone(),
                    saved_at: r.saved_at.to_rfc3339(),
                    phase: r.phase,
                    needs_attention: r.phase.needs_attention(),
                    identity: if r.identity.permanent_mac.is_some() {
                        "permanent_mac"
                    } else if r.identity.bus_id.is_some() {
                        "bus"
                    } else {
                        "name"
                    },
                    device_present: inv.is_ok().then(|| present_keys.contains(&r.key)),
                    original_mac: show_macs.then(|| r.original_mac.to_string()),
                    last_randomized_to: if show_macs {
                        r.applied_mac.map(|m| m.to_string())
                    } else {
                        None
                    },
                })
                .collect()
        })
        .unwrap_or_default();

    let state = if store.is_none() || inv.is_err() {
        "partial"
    } else {
        "succeeded"
    };
    let report = StatusReport {
        schema: SCHEMA,
        tool: "macrandom",
        version: env!("CARGO_PKG_VERSION"),
        operation: Operation {
            id: engine::new_operation_id(),
            kind: "status".into(),
            started_at,
            finished_at: Utc::now(),
            duration_ms: ms(t0),
        },
        state,
        checks,
        findings,
        limitations: vec![
            "MAC randomization is link-layer hygiene, not anonymity: DHCP, TLS, accounts and traffic patterns still identify a device.".into(),
            "Read-only local inspection; NetworkManager global defaults (NetworkManager.conf) are not read.".into(),
            "MAC addresses are omitted unless --show-macs is given.".into(),
        ],
        errors,
        backend,
        network_manager: nm.is_some(),
        systemd_networkd: networkd,
        paths: PathsJson {
            config_dir: env.paths.config_dir.display().to_string(),
            cache_dir: env.paths.cache_dir.display().to_string(),
            data_dir: env.paths.data_dir.display().to_string(),
            state_dir: env.paths.state_dir.display().to_string(),
            config_file: env.paths.config_file.display().to_string(),
        },
        saved_originals,
        nm_settings_saved: store.as_ref().map(|s| s.nm_connections.len()).unwrap_or(0),
        migrated_from: store.as_ref().and_then(|s| s.migrated_from.clone()),
        macs_redacted: !show_macs,
    };

    if env.opts.json {
        return env.opts.print_json(&report);
    }
    let mut lines = vec![
        format!("Backend:            {:?}", report.backend),
        format!(
            "NetworkManager:     {}",
            if report.network_manager { "yes" } else { "no" }
        ),
        format!(
            "systemd-networkd:   {}",
            if report.systemd_networkd { "yes" } else { "no" }
        ),
        format!("State dir:          {}", report.paths.state_dir),
        format!("Config file:        {}", report.paths.config_file),
        format!("Saved originals:    {}", report.saved_originals.len()),
    ];
    for s in &report.saved_originals {
        lines.push(format!(
            "  {}  phase={:?}{}{}",
            s.interface,
            s.phase,
            s.original_mac
                .as_deref()
                .map(|m| format!("  original={m}"))
                .unwrap_or_default(),
            if s.device_present == Some(false) {
                "  (device not present)"
            } else {
                ""
            }
        ));
    }
    lines.push(String::new());
    for f in &report.findings {
        let sev = match f.severity {
            Severity::Informational => "info",
            Severity::AttentionRecommended => "ATTENTION",
            Severity::ConfigurationIssue => "CONFIG",
        };
        lines.push(format!("[{sev}] {}", f.title));
    }
    env.opts.emit_multiline(&lines, &report)
}
