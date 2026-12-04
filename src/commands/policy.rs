use super::{confirm, emit_plan, record_history, Env};
use crate::engine::{self, apply_policy, nm_devices, plan_policy, Ctx, Outcome};
use crate::error::{MacrandomError, Result};
use crate::nm::{MacPolicy, NmConnection};
use crate::state::fsutil;
use crate::state::history::HistoryItem;
use crate::state::recovery::RecoveryStore;
use serde::Serialize;

/// How the user named the connection.
pub enum PolicyTarget<'a> {
    Device(&'a str),
    Connection(&'a str),
}

fn require_nm(env: &Env) -> Result<()> {
    if env.ops.nm_running() {
        Ok(())
    } else {
        Err(MacrandomError::DependencyMissing(
            "NetworkManager (nmcli reports it is not running)".into(),
        ))
    }
}

fn resolve(env: &Env, target: &PolicyTarget) -> Result<NmConnection> {
    require_nm(env)?;
    match target {
        PolicyTarget::Connection(c) => env.ops.nm_connection(c),
        PolicyTarget::Device(d) => {
            let dev = env
                .ops
                .nm_devices()?
                .into_iter()
                .find(|x| x.device == *d)
                .ok_or_else(|| MacrandomError::InterfaceNotFound(d.to_string()))?;
            let uuid = dev.connection_uuid.ok_or_else(|| {
                MacrandomError::Config(format!(
                    "{d} has no active NetworkManager connection; use --connection"
                ))
            })?;
            env.ops.nm_connection(&uuid)
        }
    }
}

#[derive(Serialize)]
struct PolicyRow {
    connection_uuid: String,
    connection_id: String,
    connection_type: String,
    device: Option<String>,
    active: bool,
    /// Raw value; `default` when unset.
    policy: String,
    managed_by_macrandom: bool,
    original_value_saved: Option<String>,
}

#[derive(Serialize)]
struct PolicyShow {
    schema_version: u32,
    kind: &'static str,
    network_manager: bool,
    connections: Vec<PolicyRow>,
}

pub fn cmd_policy_show(env: &Env, connection: Option<&str>) -> Result<()> {
    let store = RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir)?;
    let devs = nm_devices(env.ops);
    let mut rows = vec![];
    if let Some(devs) = &devs {
        let mut conns: Vec<(String, Option<String>)> = devs
            .iter()
            .filter_map(|d| {
                d.connection_uuid
                    .clone()
                    .map(|u| (u, Some(d.device.clone())))
            })
            .collect();
        if let Some(c) = connection {
            conns = vec![(c.to_string(), None)];
        }
        for uuid in store.nm_connections.keys() {
            if connection.is_none() && !conns.iter().any(|(u, _)| u == uuid) {
                conns.push((uuid.clone(), None));
            }
        }
        for (u, dev) in conns {
            let c = match env.ops.nm_connection(&u) {
                Ok(c) => c,
                Err(e) if connection.is_some() => return Err(e),
                Err(_) => continue,
            };
            if c.setting_key().is_none() {
                continue;
            }
            let device = dev.or_else(|| {
                devs.iter()
                    .find(|d| d.connection_uuid.as_deref() == Some(&c.uuid))
                    .map(|d| d.device.clone())
            });
            let rec = store.nm_connections.get(&c.uuid);
            rows.push(PolicyRow {
                active: device.is_some(),
                device,
                policy: if c.cloned_mac.is_empty() {
                    "default".into()
                } else {
                    c.cloned_mac.clone()
                },
                managed_by_macrandom: rec
                    .is_some_and(|r| r.phase == crate::state::recovery::NmPhase::Applied),
                original_value_saved: rec.map(|r| r.original_value.clone()),
                connection_uuid: c.uuid,
                connection_id: c.id,
                connection_type: c.conn_type,
            });
        }
    }
    let doc = PolicyShow {
        schema_version: engine::OUTPUT_SCHEMA_VERSION,
        kind: "policies",
        network_manager: devs.is_some(),
        connections: rows,
    };
    let mut lines = vec![];
    if !doc.network_manager {
        lines.push("NetworkManager is not running.".to_string());
    }
    for r in &doc.connections {
        lines.push(format!(
            "{:<36}  {:<10} {:<10} {}{}",
            r.connection_uuid,
            r.device.as_deref().unwrap_or("-"),
            r.policy,
            r.connection_id,
            if r.managed_by_macrandom {
                "  [set by macrandom]"
            } else {
                ""
            }
        ));
    }
    env.opts.emit_multiline(&lines, &doc)
}

fn run_policy(
    env: &Env,
    target: PolicyTarget,
    policy: Option<MacPolicy>,
    reconnect: bool,
) -> Result<()> {
    let conn = resolve(env, &target)?;
    let to = match policy {
        Some(p) => p.as_nm().to_string(),
        None => RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir)?
            .nm_connections
            .get(&conn.uuid)
            .map(|r| r.original_value.clone())
            .ok_or_else(|| MacrandomError::NoSavedOriginal(format!("connection '{}'", conn.id)))?,
    };
    let op = if policy.is_some() {
        "policy_set"
    } else {
        "policy_restore"
    };
    let plan = plan_policy(env.ops, &conn, &to, reconnect, op)?;
    if env.dry_run {
        return emit_plan(env, &plan);
    }
    let _lock = fsutil::try_lock(&env.paths.lock_file())?;
    confirm(env, &plan)?;
    let mut store = RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir)?;
    let ctx = Ctx {
        ops: env.ops,
        paths: env.paths,
        cfg: env.cfg,
        op_id: engine::new_operation_id(),
        interrupted: env.interrupted,
    };
    let res = {
        let _critical = crate::signal::Critical::enter();
        apply_policy(&ctx, &mut store, &conn, policy, reconnect)?
    };
    record_history(
        env,
        &ctx.op_id,
        op,
        res.outcome.as_str(),
        vec![HistoryItem {
            interface: None,
            connection: Some(conn.uuid.clone()),
            result: res.outcome.as_str().into(),
            from: Some(res.previous_value.clone()),
            to: Some(res.requested_value.clone()),
        }],
        (!res.errors.is_empty()).then(|| res.errors.join("; ")),
    );
    let human = format!(
        "connection '{}': {} {} -> {} [{}]{}",
        res.connection_id,
        res.setting,
        if res.previous_value.is_empty() {
            "(default)"
        } else {
            &res.previous_value
        },
        if res.requested_value.is_empty() {
            "(default)"
        } else {
            &res.requested_value
        },
        res.outcome.as_str(),
        match res.reconnected {
            Some(true) => " [re-activated]",
            Some(false) => " [re-activation failed]",
            None => " [applies on next activation]",
        }
    );
    env.opts.emit(&human, &res)?;
    if !env.opts.json {
        for e in &res.errors {
            eprintln!("  {e}");
        }
    }
    let msg = res.errors.join("; ");
    match res.outcome {
        Outcome::Succeeded => Ok(()),
        Outcome::FailedRolledBack if msg.contains("permission denied") => Err(
            MacrandomError::PermissionDenied(format!("{msg}; previous setting kept")),
        ),
        Outcome::FailedRolledBack => Err(MacrandomError::NotApplied(format!(
            "{msg}; previous setting restored and verified"
        ))),
        Outcome::RecoveryNeeded => Err(MacrandomError::RecoveryNeeded(msg)),
    }
}

pub fn cmd_policy_set(
    env: &Env,
    target: PolicyTarget,
    policy: MacPolicy,
    reconnect: bool,
) -> Result<()> {
    run_policy(env, target, Some(policy), reconnect)
}

pub fn cmd_policy_restore(env: &Env, target: PolicyTarget, reconnect: bool) -> Result<()> {
    run_policy(env, target, None, reconnect)
}
