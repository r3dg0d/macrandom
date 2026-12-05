//! Change engine: plans, previews, verified application and rollback.
//!
//! Rules enforced here:
//! - recovery records reach disk before any change;
//! - a change counts only after the address is read back and matches;
//! - when any interface in a multi-interface operation fails, every
//!   interface already changed in that operation is restored and verified;
//! - NetworkManager properties are recorded before modification and restored
//!   to their recorded original values.

use crate::config::{Config, Paths};
use crate::error::{MacrandomError, Result};
use crate::iface::Interface;
use crate::mac::{MacAddress, RandomizeMode};
use crate::nm::{policy_expectation, MacPolicy, NmConnection, NmDevice, PolicyExpectation};
use crate::state::recovery::{NmPhase, Phase, RecoveryStore};
use crate::system::NetOps;
use serde::Serialize;
use tracing::{info, warn};

pub const OUTPUT_SCHEMA_VERSION: u32 = 2;

/// Shared context for one operation.
pub struct Ctx<'a> {
    pub ops: &'a dyn NetOps,
    pub paths: &'a Paths,
    pub cfg: &'a Config,
    pub op_id: String,
    pub interrupted: &'a dyn Fn() -> bool,
}

pub fn new_operation_id() -> String {
    use rand::Rng;
    format!(
        "{}-{:08x}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
        rand::thread_rng().gen::<u32>()
    )
}

/// Current interface inventory.
pub fn inventory(ops: &dyn NetOps, extra_skip: &[String]) -> Result<Vec<Interface>> {
    let mut v: Vec<Interface> = ops
        .links()?
        .iter()
        .map(|l| Interface::from_link(l, |n| ops.ethtool_permanent(n)).with_extra_skip(extra_skip))
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

/// NetworkManager devices, or `None` when NM is not running / not installed.
pub fn nm_devices(ops: &dyn NetOps) -> Option<Vec<NmDevice>> {
    if !ops.nm_running() {
        return None;
    }
    match ops.nm_devices() {
        Ok(d) => Some(d),
        Err(e) => {
            warn!("nmcli device status failed: {e}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Plans / previews

#[derive(Debug, Clone, Serialize)]
pub struct Impact {
    pub interface: Option<String>,
    pub connection_uuid: Option<String>,
    pub connection_id: Option<String>,
    /// True if the active connection will be interrupted by this operation.
    pub will_drop: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanStep {
    pub interface: String,
    pub from_mac: Option<String>,
    /// For random modes this is a sample; a fresh address is generated when
    /// the operation is applied.
    pub to_mac: String,
    pub was_up: bool,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NmChange {
    pub connection_uuid: String,
    pub connection_id: String,
    pub setting: String,
    /// `""` means unset (NetworkManager default).
    pub from: String,
    pub to: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub schema_version: u32,
    pub kind: &'static str,
    pub operation: String,
    pub disruptive: bool,
    pub steps: Vec<PlanStep>,
    pub nm_changes: Vec<NmChange>,
    pub impact: Vec<Impact>,
    /// Exact commands that need CAP_NET_ADMIN (runtime link changes).
    pub privileged_commands: Vec<String>,
    /// Commands authorised by NetworkManager's polkit policy (no root needed
    /// in an active local session).
    pub polkit_commands: Vec<String>,
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn new(operation: &str) -> Self {
        Self {
            schema_version: OUTPUT_SCHEMA_VERSION,
            kind: "plan",
            operation: operation.to_string(),
            disruptive: false,
            steps: vec![],
            nm_changes: vec![],
            impact: vec![],
            privileged_commands: vec![],
            polkit_commands: vec![],
            warnings: vec![],
        }
    }

    pub fn human_lines(&self) -> Vec<String> {
        let mut l = vec![format!("Plan: {}", self.operation)];
        for s in &self.steps {
            l.push(format!(
                "  {}: {} -> {}{}",
                s.interface,
                s.from_mac.as_deref().unwrap_or("?"),
                s.to_mac,
                if s.was_up {
                    " (link goes down and up)"
                } else {
                    ""
                }
            ));
        }
        for c in &self.nm_changes {
            l.push(format!(
                "  NM connection '{}': {} {} -> {}",
                c.connection_id,
                c.setting,
                if c.from.is_empty() {
                    "(default)"
                } else {
                    &c.from
                },
                c.to
            ));
        }
        for i in &self.impact {
            l.push(format!(
                "  impact: {}{}{}",
                if i.will_drop { "WILL DROP " } else { "" },
                i.connection_id
                    .as_deref()
                    .map(|c| format!("connection '{c}' "))
                    .unwrap_or_default(),
                i.reason
            ));
        }
        if !self.privileged_commands.is_empty() {
            l.push("  needs CAP_NET_ADMIN:".into());
            l.extend(self.privileged_commands.iter().map(|c| format!("    {c}")));
        }
        if !self.polkit_commands.is_empty() {
            l.push("  via NetworkManager (polkit):".into());
            l.extend(self.polkit_commands.iter().map(|c| format!("    {c}")));
        }
        l.extend(self.warnings.iter().map(|w| format!("  warning: {w}")));
        l
    }
}

/// One interface to change at runtime.
#[derive(Debug, Clone)]
pub struct ChangePlan {
    pub iface: Interface,
    pub from: MacAddress,
    pub to: MacAddress,
    pub nm_device: Option<NmDevice>,
    /// Connection whose cloned-mac-address will be set to `to` (--persistent).
    pub persist: Option<NmConnection>,
}

/// Build runtime change plans and the preview document.
pub fn plan_randomize(
    ops: &dyn NetOps,
    targets: &[Interface],
    mode: RandomizeMode,
    persistent: bool,
) -> Result<(Vec<ChangePlan>, Plan)> {
    let nm = nm_devices(ops);
    let mut plan = Plan::new("randomize");
    let mut changes = Vec::new();
    for iface in targets {
        let from = iface.current_mac.ok_or_else(|| {
            MacrandomError::Other(format!(
                "cannot read current MAC for {}; refusing to change it",
                iface.name
            ))
        })?;
        let to = mode.generate(&from);
        let dev = nm
            .as_ref()
            .and_then(|d| d.iter().find(|d| d.device == iface.name).cloned());
        let mut persist = None;
        if persistent {
            match dev.as_ref().and_then(|d| d.connection_uuid.clone()) {
                Some(uuid) => match ops.nm_connection(&uuid) {
                    Ok(c) if c.setting_key().is_some() => persist = Some(c),
                    Ok(c) => plan.warnings.push(format!(
                        "{}: connection type '{}' has no cloned-mac-address; runtime change only",
                        iface.name, c.conn_type
                    )),
                    Err(e) => plan.warnings.push(format!(
                        "{}: cannot read NetworkManager connection ({e}); runtime change only",
                        iface.name
                    )),
                },
                None => plan.warnings.push(format!(
                    "{}: no active NetworkManager connection; --persistent has no effect",
                    iface.name
                )),
            }
        }
        let mut commands = Vec::new();
        let m = to.to_string_canonical();
        let mut argvs: Vec<Vec<&str>> = vec![];
        if iface.is_up {
            argvs.push(vec!["link", "set", "dev", &iface.name, "down"]);
        }
        argvs.push(vec!["link", "set", "dev", &iface.name, "address", &m]);
        if iface.is_up {
            argvs.push(vec!["link", "set", "dev", &iface.name, "up"]);
        }
        for a in argvs {
            let c = ops.privileged_argv(&a).join(" ");
            commands.push(c.clone());
            if !plan.privileged_commands.contains(&c) {
                plan.privileged_commands.push(c);
            }
        }
        if iface.is_up {
            plan.disruptive = true;
            plan.impact.push(Impact {
                interface: Some(iface.name.clone()),
                connection_uuid: dev.as_ref().and_then(|d| d.connection_uuid.clone()),
                connection_id: dev.as_ref().and_then(|d| d.connection_id.clone()),
                will_drop: true,
                reason: "the link is taken down to change its address; open connections on it drop and must reconnect".into(),
            });
        }
        if let Some(d) = &dev {
            if d.managed() && d.connection_uuid.is_some() && persist.is_none() {
                if let Some(c) = d
                    .connection_uuid
                    .as_deref()
                    .and_then(|u| ops.nm_connection(u).ok())
                {
                    let p = if c.cloned_mac.is_empty() {
                        "default".to_string()
                    } else {
                        c.cloned_mac.clone()
                    };
                    plan.warnings.push(format!(
                        "{}: NetworkManager manages this device (cloned-mac-address={p}); it may replace a runtime address on the next activation. Consider `macrandom policy set`.",
                        iface.name
                    ));
                }
            }
        }
        if let Some(c) = &persist {
            let key = c.setting_key().expect("checked");
            let cmd = format!("nmcli connection modify {} {key} {m}", c.uuid);
            plan.polkit_commands.push(cmd.clone());
            plan.nm_changes.push(NmChange {
                connection_uuid: c.uuid.clone(),
                connection_id: c.id.clone(),
                setting: key.to_string(),
                from: c.cloned_mac.clone(),
                to: m.clone(),
                command: cmd,
            });
        }
        if mode == RandomizeMode::VendorPreserving {
            plan.warnings.push(format!(
                "{}: vendor-preserving mode produces a globally-administered address that could coincide with another device's; prefer the default locally-administered mode",
                iface.name
            ));
        }
        plan.steps.push(PlanStep {
            interface: iface.name.clone(),
            from_mac: Some(from.to_string()),
            to_mac: m,
            was_up: iface.is_up,
            commands,
        });
        changes.push(ChangePlan {
            iface: iface.clone(),
            from,
            to,
            nm_device: dev,
            persist,
        });
    }
    Ok((changes, plan))
}

// ---------------------------------------------------------------------------
// Results

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    /// Failed; everything changed in this operation was restored and verified.
    FailedRolledBack,
    /// Failed and at least one restore could not be verified.
    RecoveryNeeded,
}

impl Outcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Outcome::Succeeded => "succeeded",
            Outcome::FailedRolledBack => "failed_rolled_back",
            Outcome::RecoveryNeeded => "recovery_needed",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeResult {
    pub interface: String,
    pub old_mac: Option<String>,
    pub new_mac: String,
    pub mode: String,
    pub persistent_nm: bool,
    pub dry_run: bool,
    /// `applied`, `rolled_back`, `rollback_failed`, `not_attempted`.
    pub status: String,
    /// Address read back after the operation (None if unreadable).
    pub read_back_mac: Option<String>,
    pub verified: bool,
    /// NetworkManager re-activation check: None when not applicable.
    pub reconnected: Option<bool>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpReport {
    pub schema_version: u32,
    pub kind: &'static str,
    pub operation: String,
    pub operation_id: String,
    pub outcome: Outcome,
    pub dry_run: bool,
    pub results: Vec<ChangeResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl OpReport {
    pub fn into_result(self) -> (Self, Option<MacrandomError>) {
        let err = match self.outcome {
            Outcome::Succeeded => None,
            Outcome::FailedRolledBack => Some(match self.error.as_deref() {
                Some("interrupted") => MacrandomError::Interrupted,
                Some(e) if e.contains("permission denied") => MacrandomError::PermissionDenied(
                    format!("{e}; prior state restored and verified"),
                ),
                e => MacrandomError::NotApplied(format!(
                    "{}; prior state restored and verified",
                    e.unwrap_or("operation failed")
                )),
            }),
            Outcome::RecoveryNeeded => Some(MacrandomError::RecoveryNeeded(format!(
                "{}; run `macrandom status` and `macrandom restore`",
                self.error
                    .as_deref()
                    .unwrap_or("rollback could not be verified")
            ))),
        };
        (self, err)
    }
}

fn read_back(ops: &dyn NetOps, name: &str) -> Result<Option<MacAddress>> {
    Ok(ops.link(name)?.and_then(|l| l.address))
}

/// down → set → up. The link is brought back up even if setting failed.
fn runtime_set(ops: &dyn NetOps, name: &str, mac: &MacAddress, was_up: bool) -> Result<()> {
    if was_up {
        ops.set_down(name)?;
    }
    let set = ops.set_address(name, mac);
    if was_up {
        if let Err(e) = ops.set_up(name) {
            warn!("failed to bring {name} back up: {e}");
            if set.is_ok() {
                return Err(e);
            }
        }
    }
    set
}

/// Poll NetworkManager until `device` is connected again.
fn wait_connected(ctx: &Ctx, device: &str) -> bool {
    let polls = ctx.cfg.reconnect_timeout_secs * 2;
    for i in 0..=polls {
        if let Ok(devs) = ctx.ops.nm_devices() {
            if devs.iter().any(|d| d.device == device && d.connected()) {
                return true;
            }
        }
        if i < polls {
            ctx.ops.settle(500);
        }
    }
    false
}

/// Check that a previously connected device comes back; try one explicit
/// re-activation if it does not.
fn ensure_reconnected(ctx: &Ctx, dev: &NmDevice) -> std::result::Result<(), String> {
    if wait_connected(ctx, &dev.device) {
        return Ok(());
    }
    let Some(uuid) = &dev.connection_uuid else {
        return Err("connection did not come back".into());
    };
    info!("{}: re-activating connection {uuid}", dev.device);
    if let Err(e) = ctx.ops.nm_up(uuid) {
        return Err(format!("reconnect failed: {e}"));
    }
    if wait_connected(ctx, &dev.device) {
        Ok(())
    } else {
        Err("connection did not come back after re-activation".into())
    }
}

/// Apply runtime changes with verification and full rollback on failure.
pub fn apply_randomize(
    ctx: &Ctx,
    store: &mut RecoveryStore,
    plans: &[ChangePlan],
    mode: RandomizeMode,
) -> Result<OpReport> {
    // 1. Persist originals for every target before touching anything.
    let mut keys = Vec::new();
    for p in plans {
        let k = store.remember(&p.iface, p.from, &ctx.op_id);
        if let Some(r) = store.get_mut(&k) {
            r.requested_mac = Some(p.to);
        }
        keys.push(k);
    }
    store.save(&ctx.paths.state_dir)?;

    let mut results: Vec<ChangeResult> = plans
        .iter()
        .map(|p| ChangeResult {
            interface: p.iface.name.clone(),
            old_mac: Some(p.from.to_string()),
            new_mac: p.to.to_string(),
            mode: mode.to_string(),
            persistent_nm: false,
            dry_run: false,
            status: "not_attempted".into(),
            read_back_mac: None,
            verified: false,
            reconnected: None,
            errors: vec![],
        })
        .collect();
    let mut nm_touched = vec![false; plans.len()];
    let mut failure: Option<(usize, String)> = None;

    for (i, p) in plans.iter().enumerate() {
        if (ctx.interrupted)() {
            if i == 0 {
                return Ok(OpReport {
                    schema_version: OUTPUT_SCHEMA_VERSION,
                    kind: "result",
                    operation: "randomize".into(),
                    operation_id: ctx.op_id.clone(),
                    outcome: Outcome::FailedRolledBack,
                    dry_run: false,
                    results,
                    error: Some("interrupted".into()),
                });
            }
            failure = Some((i - 1, "interrupted".into()));
            break;
        }
        let key = &keys[i];
        store.set_phase(key, Phase::Applying);
        if let Err(e) = store.save(&ctx.paths.state_dir) {
            if i == 0 {
                return Err(e);
            }
            failure = Some((i - 1, format!("cannot update recovery record: {e}")));
            break;
        }
        let name = &p.iface.name;
        info!("randomizing {name}: {} -> {}", p.from, p.to);
        let step = runtime_set(ctx.ops, name, &p.to, p.iface.is_up);
        ctx.ops.settle(ctx.cfg.verify_settle_ms);
        let rb = read_back(ctx.ops, name);
        let r = &mut results[i];
        if let Ok(v) = &rb {
            r.read_back_mac = v.map(|m| m.to_string());
        }
        let err = match (&step, &rb) {
            (Err(e), _) => Some(e.to_string()),
            (Ok(()), Err(e)) => Some(format!("cannot read back address: {e}")),
            (Ok(()), Ok(Some(m))) if *m == p.to => None,
            (Ok(()), Ok(Some(m))) => Some(format!(
                "driver did not apply the address: requested {}, read back {m}",
                p.to
            )),
            (Ok(()), Ok(None)) => Some("interface disappeared during the change".into()),
        };
        if let Some(e) = err {
            r.errors.push(e.clone());
            failure = Some((i, format!("{name}: {e}")));
            break;
        }
        r.verified = true;
        r.status = "applied".into();
        if let Some(rec) = store.get_mut(key) {
            rec.phase = Phase::Applied;
            rec.applied_mac = Some(p.to);
            rec.updated_at = chrono::Utc::now();
        }
        store.save(&ctx.paths.state_dir)?;

        if let Some(conn) = &p.persist {
            let skey = conn.setting_key().expect("checked in plan");
            store.remember_nm(conn, skey, &ctx.op_id, Some(key));
            store.save(&ctx.paths.state_dir)?;
            nm_touched[i] = true;
            let m = p.to.to_string_canonical();
            let res = ctx
                .ops
                .nm_set_cloned(&conn.uuid, skey, &m)
                .and_then(|_| ctx.ops.nm_connection(&conn.uuid));
            match res {
                Ok(c) if c.cloned_mac.eq_ignore_ascii_case(&m) => {
                    if let Some(n) = store.nm_connections.get_mut(&conn.uuid) {
                        n.phase = NmPhase::Applied;
                        n.applied_value = Some(m);
                    }
                    store.save(&ctx.paths.state_dir)?;
                    results[i].persistent_nm = true;
                }
                Ok(c) => {
                    let e = format!(
                        "NetworkManager kept cloned-mac-address='{}' after modification",
                        c.cloned_mac
                    );
                    results[i].errors.push(e.clone());
                    failure = Some((i, format!("{name}: {e}")));
                    break;
                }
                Err(e) => {
                    results[i].errors.push(e.to_string());
                    failure = Some((i, format!("{name}: {e}")));
                    break;
                }
            }
        }

        if ctx.cfg.reconnect_timeout_secs > 0 {
            if let Some(dev) = p.nm_device.as_ref().filter(|d| d.connected()) {
                match ensure_reconnected(ctx, dev) {
                    Ok(()) => results[i].reconnected = Some(true),
                    Err(e) => {
                        results[i].reconnected = Some(false);
                        results[i].errors.push(e.clone());
                        failure = Some((i, format!("{name}: {e}")));
                        break;
                    }
                }
            }
        }
    }

    let Some((last, error)) = failure else {
        return Ok(OpReport {
            schema_version: OUTPUT_SCHEMA_VERSION,
            kind: "result",
            operation: "randomize".into(),
            operation_id: ctx.op_id.clone(),
            outcome: Outcome::Succeeded,
            dry_run: false,
            results,
            error: None,
        });
    };

    // Roll back everything this operation touched, newest first.
    let mut all_ok = true;
    for j in (0..=last).rev() {
        let ok = rollback_one(
            ctx,
            store,
            &plans[j],
            &keys[j],
            nm_touched[j],
            &mut results[j],
        );
        all_ok &= ok;
    }
    let _ = store.save(&ctx.paths.state_dir);
    Ok(OpReport {
        schema_version: OUTPUT_SCHEMA_VERSION,
        kind: "result",
        operation: "randomize".into(),
        operation_id: ctx.op_id.clone(),
        outcome: if all_ok {
            Outcome::FailedRolledBack
        } else {
            Outcome::RecoveryNeeded
        },
        dry_run: false,
        results,
        error: Some(error),
    })
}

fn rollback_one(
    ctx: &Ctx,
    store: &mut RecoveryStore,
    p: &ChangePlan,
    key: &str,
    nm_touched: bool,
    r: &mut ChangeResult,
) -> bool {
    let name = &p.iface.name;
    let mut ok = true;
    if nm_touched {
        if let Err(e) = restore_nm_record(
            ctx,
            store,
            p.persist
                .as_ref()
                .map(|c| c.uuid.as_str())
                .unwrap_or_default(),
        ) {
            r.errors
                .push(format!("rollback of NetworkManager setting: {e}"));
            ok = false;
        }
        r.persistent_nm = false;
    }
    let attempt = (|| -> Result<Option<MacAddress>> {
        let link = ctx
            .ops
            .link(name)?
            .ok_or_else(|| MacrandomError::InterfaceNotFound(name.clone()))?;
        if link.address != Some(p.from) {
            runtime_set(ctx.ops, name, &p.from, p.iface.is_up)?;
        } else if p.iface.is_up && !link.admin_up {
            ctx.ops.set_up(name)?;
        }
        ctx.ops.settle(ctx.cfg.verify_settle_ms);
        read_back(ctx.ops, name)
    })();
    match attempt {
        Ok(Some(m)) if m == p.from => {
            r.read_back_mac = Some(m.to_string());
        }
        Ok(other) => {
            r.read_back_mac = other.map(|m| m.to_string());
            r.errors.push(format!(
                "rollback read back {} instead of {}",
                r.read_back_mac.as_deref().unwrap_or("nothing"),
                p.from
            ));
            ok = false;
        }
        Err(e) => {
            r.errors.push(format!("rollback failed: {e}"));
            ok = false;
        }
    }
    if ok && ctx.cfg.reconnect_timeout_secs > 0 {
        if let Some(dev) = p.nm_device.as_ref().filter(|d| d.connected()) {
            match ensure_reconnected(ctx, dev) {
                Ok(()) => r.reconnected = Some(true),
                Err(e) => {
                    r.reconnected = Some(false);
                    r.errors.push(format!("original address restored but {e}"));
                }
            }
        }
    }
    r.verified = ok;
    r.status = if ok { "rolled_back" } else { "rollback_failed" }.into();
    if let Some(rec) = store.get_mut(key) {
        rec.phase = if ok {
            Phase::RolledBack
        } else {
            Phase::RollbackFailed
        };
        rec.applied_mac = None;
        rec.errors = r.errors.clone();
        rec.updated_at = chrono::Utc::now();
    }
    ok
}

/// Put a connection property back to its recorded original value and verify.
pub fn restore_nm_record(ctx: &Ctx, store: &mut RecoveryStore, uuid: &str) -> Result<()> {
    let rec = store.nm_connections.get(uuid).cloned().ok_or_else(|| {
        MacrandomError::NoSavedOriginal(format!("NetworkManager connection {uuid}"))
    })?;
    let res = ctx
        .ops
        .nm_set_cloned(uuid, &rec.setting_key, &rec.original_value)
        .and_then(|_| ctx.ops.nm_connection(uuid));
    let ok = match &res {
        Ok(c) => c.cloned_mac.eq_ignore_ascii_case(&rec.original_value),
        Err(_) => false,
    };
    if let Some(n) = store.nm_connections.get_mut(uuid) {
        n.phase = if ok {
            NmPhase::Restored
        } else {
            NmPhase::RestoreFailed
        };
        n.updated_at = chrono::Utc::now();
    }
    store.save(&ctx.paths.state_dir)?;
    match res {
        Err(e) => Err(e),
        Ok(_) if ok => Ok(()),
        Ok(c) => Err(MacrandomError::NotApplied(format!(
            "{} is '{}' after restoring '{}'",
            rec.setting_key, c.cloned_mac, rec.original_value
        ))),
    }
}

// ---------------------------------------------------------------------------
// Restore

pub struct RestoreTarget {
    pub key: String,
    pub iface: Interface,
    pub to: MacAddress,
    pub nm_device: Option<NmDevice>,
}

pub fn plan_restore(
    ops: &dyn NetOps,
    targets: &[RestoreTarget],
    nm_uuids: &[(String, String, String, String)],
) -> Plan {
    let mut plan = Plan::new("restore");
    for t in targets {
        let m = t.to.to_string_canonical();
        let mut commands = vec![];
        if t.iface.current_mac != Some(t.to) {
            let mut argvs: Vec<Vec<&str>> = vec![];
            if t.iface.is_up {
                argvs.push(vec!["link", "set", "dev", &t.iface.name, "down"]);
            }
            argvs.push(vec!["link", "set", "dev", &t.iface.name, "address", &m]);
            if t.iface.is_up {
                argvs.push(vec!["link", "set", "dev", &t.iface.name, "up"]);
            }
            for a in argvs {
                let c = ops.privileged_argv(&a).join(" ");
                commands.push(c.clone());
                plan.privileged_commands.push(c);
            }
            if t.iface.is_up {
                plan.disruptive = true;
                plan.impact.push(Impact {
                    interface: Some(t.iface.name.clone()),
                    connection_uuid: t.nm_device.as_ref().and_then(|d| d.connection_uuid.clone()),
                    connection_id: t.nm_device.as_ref().and_then(|d| d.connection_id.clone()),
                    will_drop: true,
                    reason: "the link is taken down to restore its address".into(),
                });
            }
        }
        plan.steps.push(PlanStep {
            interface: t.iface.name.clone(),
            from_mac: t.iface.current_mac.map(|m| m.to_string()),
            to_mac: m,
            was_up: t.iface.is_up,
            commands,
        });
    }
    for (uuid, id, key, from) in nm_uuids {
        let cmd = format!(
            "nmcli connection modify {uuid} {key} {}",
            if from.is_empty() { "\"\"" } else { from }
        );
        plan.polkit_commands.push(cmd.clone());
        plan.nm_changes.push(NmChange {
            connection_uuid: uuid.clone(),
            connection_id: id.clone(),
            setting: key.clone(),
            from: "(current)".into(),
            to: from.clone(),
            command: cmd,
        });
    }
    plan
}

pub fn apply_restore(
    ctx: &Ctx,
    store: &mut RecoveryStore,
    targets: &[RestoreTarget],
    clear_nm: bool,
) -> Result<OpReport> {
    let mut results = vec![];
    let mut all_ok = true;
    let mut first_err = None;
    for t in targets {
        let name = &t.iface.name;
        let mut r = ChangeResult {
            interface: name.clone(),
            old_mac: t.iface.current_mac.map(|m| m.to_string()),
            new_mac: t.to.to_string(),
            mode: "restore".into(),
            persistent_nm: false,
            dry_run: false,
            status: "not_attempted".into(),
            read_back_mac: None,
            verified: false,
            reconnected: None,
            errors: vec![],
        };
        if (ctx.interrupted)() {
            r.errors.push("interrupted before this interface".into());
            all_ok = false;
            first_err.get_or_insert_with(|| "interrupted".to_string());
            results.push(r);
            continue;
        }
        store.set_phase(&t.key, Phase::Restoring);
        store.save(&ctx.paths.state_dir)?;
        let mut ok = true;
        if clear_nm {
            let uuids: Vec<String> = store
                .nm_connections
                .values()
                .filter(|n| n.device_key.as_deref() == Some(&t.key) && n.phase != NmPhase::Restored)
                .map(|n| n.uuid.clone())
                .collect();
            for u in uuids {
                match restore_nm_record(ctx, store, &u) {
                    Ok(()) => r.persistent_nm = true,
                    Err(e) => {
                        r.errors.push(format!("NetworkManager setting: {e}"));
                        ok = false;
                    }
                }
            }
        }
        let attempt = (|| -> Result<Option<MacAddress>> {
            if t.iface.current_mac != Some(t.to) {
                runtime_set(ctx.ops, name, &t.to, t.iface.is_up)?;
                ctx.ops.settle(ctx.cfg.verify_settle_ms);
            }
            read_back(ctx.ops, name)
        })();
        match attempt {
            Ok(Some(m)) if m == t.to => r.read_back_mac = Some(m.to_string()),
            Ok(other) => {
                r.read_back_mac = other.map(|m| m.to_string());
                r.errors.push(format!(
                    "read back {} instead of {}",
                    r.read_back_mac.as_deref().unwrap_or("nothing"),
                    t.to
                ));
                ok = false;
            }
            Err(e) => {
                r.errors.push(e.to_string());
                ok = false;
            }
        }
        if ok && ctx.cfg.reconnect_timeout_secs > 0 && t.iface.current_mac != Some(t.to) {
            if let Some(dev) = t.nm_device.as_ref().filter(|d| d.connected()) {
                match ensure_reconnected(ctx, dev) {
                    Ok(()) => r.reconnected = Some(true),
                    Err(e) => {
                        r.reconnected = Some(false);
                        r.errors.push(format!("address restored but {e}"));
                    }
                }
            }
        }
        r.verified = ok;
        r.status = if ok { "restored" } else { "restore_failed" }.into();
        if let Some(rec) = store.get_mut(&t.key) {
            rec.phase = if ok {
                Phase::Restored
            } else {
                Phase::RestoreFailed
            };
            rec.interface = name.clone();
            rec.applied_mac = None;
            rec.errors = r.errors.clone();
            rec.updated_at = chrono::Utc::now();
        }
        store.save(&ctx.paths.state_dir)?;
        if !ok {
            all_ok = false;
            first_err.get_or_insert_with(|| format!("{name}: {}", r.errors.join("; ")));
        }
        results.push(r);
    }
    Ok(OpReport {
        schema_version: OUTPUT_SCHEMA_VERSION,
        kind: "result",
        operation: "restore".into(),
        operation_id: ctx.op_id.clone(),
        outcome: if all_ok {
            Outcome::Succeeded
        } else {
            Outcome::RecoveryNeeded
        },
        dry_run: false,
        results,
        error: first_err,
    })
}

// ---------------------------------------------------------------------------
// NetworkManager policies

#[derive(Debug, Clone, Serialize)]
pub struct PolicyResult {
    pub schema_version: u32,
    pub kind: &'static str,
    pub operation: String,
    pub operation_id: String,
    pub outcome: Outcome,
    pub connection_uuid: String,
    pub connection_id: String,
    pub setting: String,
    pub previous_value: String,
    pub requested_value: String,
    pub read_back_value: Option<String>,
    pub reconnected: Option<bool>,
    /// `verified`, `mismatch`, `unverifiable`, `not_checked`.
    pub device_address_check: String,
    pub errors: Vec<String>,
}

pub fn plan_policy(
    ops: &dyn NetOps,
    conn: &NmConnection,
    to: &str,
    reconnect: bool,
    operation: &str,
) -> Result<Plan> {
    let key = conn.setting_key().ok_or_else(|| {
        MacrandomError::Config(format!(
            "connection '{}' has type '{}', which has no cloned-mac-address",
            conn.id, conn.conn_type
        ))
    })?;
    let mut plan = Plan::new(operation);
    let shown = if to.is_empty() { "\"\"" } else { to };
    let cmd = format!("nmcli connection modify {} {key} {shown}", conn.uuid);
    plan.polkit_commands.push(cmd.clone());
    plan.nm_changes.push(NmChange {
        connection_uuid: conn.uuid.clone(),
        connection_id: conn.id.clone(),
        setting: key.to_string(),
        from: conn.cloned_mac.clone(),
        to: to.to_string(),
        command: cmd,
    });
    let active = nm_devices(ops)
        .unwrap_or_default()
        .into_iter()
        .find(|d| d.connection_uuid.as_deref() == Some(&conn.uuid));
    match (&active, reconnect) {
        (Some(d), true) => {
            plan.disruptive = true;
            plan.polkit_commands
                .push(format!("nmcli connection up {}", conn.uuid));
            plan.impact.push(Impact {
                interface: Some(d.device.clone()),
                connection_uuid: Some(conn.uuid.clone()),
                connection_id: Some(conn.id.clone()),
                will_drop: true,
                reason: "the connection is re-activated to apply the policy now".into(),
            });
        }
        (Some(d), false) => plan.impact.push(Impact {
            interface: Some(d.device.clone()),
            connection_uuid: Some(conn.uuid.clone()),
            connection_id: Some(conn.id.clone()),
            will_drop: false,
            reason: "active connection keeps its current address until it is next activated (use --reconnect to apply now)".into(),
        }),
        (None, _) => plan.impact.push(Impact {
            interface: None,
            connection_uuid: Some(conn.uuid.clone()),
            connection_id: Some(conn.id.clone()),
            will_drop: false,
            reason: "connection is not active; the policy applies on its next activation".into(),
        }),
    }
    Ok(plan)
}

/// Set (or restore) a connection's cloned-mac-address with verification.
/// `restore`: write the recorded original instead of `policy`.
pub fn apply_policy(
    ctx: &Ctx,
    store: &mut RecoveryStore,
    conn: &NmConnection,
    policy: Option<MacPolicy>,
    reconnect: bool,
) -> Result<PolicyResult> {
    let key = conn
        .setting_key()
        .ok_or_else(|| {
            MacrandomError::Config(format!("connection '{}' is not wifi/ethernet", conn.id))
        })?
        .to_string();
    let restoring = policy.is_none();
    let target = match policy {
        Some(p) => p.as_nm().to_string(),
        None => store
            .nm_connections
            .get(&conn.uuid)
            .map(|r| r.original_value.clone())
            .ok_or_else(|| MacrandomError::NoSavedOriginal(format!("connection '{}'", conn.id)))?,
    };
    let active = nm_devices(ctx.ops)
        .unwrap_or_default()
        .into_iter()
        .find(|d| d.connection_uuid.as_deref() == Some(&conn.uuid));
    let mut res = PolicyResult {
        schema_version: OUTPUT_SCHEMA_VERSION,
        kind: "result",
        operation: if restoring {
            "policy_restore"
        } else {
            "policy_set"
        }
        .into(),
        operation_id: ctx.op_id.clone(),
        outcome: Outcome::Succeeded,
        connection_uuid: conn.uuid.clone(),
        connection_id: conn.id.clone(),
        setting: key.clone(),
        previous_value: conn.cloned_mac.clone(),
        requested_value: target.clone(),
        read_back_value: None,
        reconnected: None,
        device_address_check: "not_checked".into(),
        errors: vec![],
    };
    if !restoring {
        store.remember_nm(conn, &key, &ctx.op_id, None);
        store.save(&ctx.paths.state_dir)?;
    }
    // Write and read back.
    let write = ctx
        .ops
        .nm_set_cloned(&conn.uuid, &key, &target)
        .and_then(|_| ctx.ops.nm_connection(&conn.uuid));
    let written_ok = match write {
        Ok(c) => {
            res.read_back_value = Some(c.cloned_mac.clone());
            if c.cloned_mac.eq_ignore_ascii_case(&target) {
                true
            } else {
                res.errors.push(format!(
                    "NetworkManager reports '{}' after setting '{target}'",
                    c.cloned_mac
                ));
                false
            }
        }
        Err(e) => {
            res.errors.push(e.to_string());
            false
        }
    };
    if !written_ok {
        // Put the previous value back (best effort) and verify by reading it.
        let _ = ctx.ops.nm_set_cloned(&conn.uuid, &key, &conn.cloned_mac);
        let back = ctx.ops.nm_connection(&conn.uuid);
        res.outcome = match back {
            Ok(c) if c.cloned_mac.eq_ignore_ascii_case(&conn.cloned_mac) => {
                Outcome::FailedRolledBack
            }
            _ => Outcome::RecoveryNeeded,
        };
        return Ok(res);
    }
    if let Some(n) = store.nm_connections.get_mut(&conn.uuid) {
        n.phase = if restoring {
            NmPhase::Restored
        } else {
            NmPhase::Applied
        };
        n.applied_value = (!restoring).then(|| target.clone());
        n.updated_at = chrono::Utc::now();
    }
    store.save(&ctx.paths.state_dir)?;

    if reconnect {
        if let Some(dev) = active {
            let up = ctx.ops.nm_up(&conn.uuid);
            let ok_up = up.is_ok() && wait_connected(ctx, &dev.device);
            res.reconnected = Some(ok_up);
            let mut failed = !ok_up;
            if let Err(e) = up {
                res.errors.push(format!("re-activation failed: {e}"));
            } else if !ok_up {
                res.errors
                    .push("connection did not come back after re-activation".into());
            }
            if ok_up {
                ctx.ops.settle(ctx.cfg.verify_settle_ms);
                res.device_address_check = check_policy_effect(ctx.ops, &dev.device, &target);
                if res.device_address_check == "mismatch" {
                    res.errors.push(format!(
                        "{}: device address does not match policy '{target}'",
                        dev.device
                    ));
                    failed = true;
                }
            }
            if failed {
                // Revert the property and bring the connection back.
                let prev = &conn.cloned_mac;
                let reverted = ctx
                    .ops
                    .nm_set_cloned(&conn.uuid, &key, prev)
                    .and_then(|_| ctx.ops.nm_connection(&conn.uuid))
                    .map(|c| c.cloned_mac.eq_ignore_ascii_case(prev))
                    .unwrap_or(false);
                let back_up = ctx.ops.nm_up(&conn.uuid).is_ok() && wait_connected(ctx, &dev.device);
                if let Some(n) = store.nm_connections.get_mut(&conn.uuid) {
                    n.phase = if reverted {
                        NmPhase::Restored
                    } else {
                        NmPhase::RestoreFailed
                    };
                    n.applied_value = None;
                }
                store.save(&ctx.paths.state_dir)?;
                if !back_up {
                    res.errors
                        .push("connection could not be re-activated after reverting".into());
                }
                res.outcome = if reverted && back_up {
                    Outcome::FailedRolledBack
                } else {
                    Outcome::RecoveryNeeded
                };
            }
        }
    }
    Ok(res)
}

fn check_policy_effect(ops: &dyn NetOps, device: &str, policy: &str) -> String {
    let link = match ops.link(device) {
        Ok(Some(l)) => l,
        _ => return "unverifiable".into(),
    };
    let iface = Interface::from_link(&link, |n| ops.ethtool_permanent(n));
    let Some(cur) = iface.current_mac else {
        return "unverifiable".into();
    };
    match policy_expectation(policy) {
        PolicyExpectation::EqualsPermanent => match iface.permanent_mac {
            Some(p) if p == cur => "verified".into(),
            Some(_) => "mismatch".into(),
            None => "unverifiable".into(),
        },
        PolicyExpectation::LocallyAdministered => {
            if cur.is_locally_administered() && Some(cur) != iface.permanent_mac {
                "verified".into()
            } else {
                "mismatch".into()
            }
        }
        PolicyExpectation::Unverifiable => "unverifiable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{mac, FakeNet};

    struct T {
        _d: tempfile::TempDir,
        paths: Paths,
        cfg: Config,
    }

    fn setup() -> T {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        let cfg = Config {
            reconnect_timeout_secs: 1,
            ..Default::default()
        };
        T { _d: d, paths, cfg }
    }

    fn no() -> bool {
        false
    }

    fn ctx<'a>(t: &'a T, ops: &'a FakeNet, intr: &'a dyn Fn() -> bool) -> Ctx<'a> {
        Ctx {
            ops,
            paths: &t.paths,
            cfg: &t.cfg,
            op_id: "op-test".into(),
            interrupted: intr,
        }
    }

    fn two(net: &FakeNet) -> Vec<Interface> {
        net.add_link("enfake0", 1, Some(1), true);
        net.add_link("enfake1", 2, Some(2), true);
        inventory(net, &[]).unwrap()
    }

    fn load(t: &T) -> RecoveryStore {
        RecoveryStore::load(&t.paths.state_dir, &t.paths.data_dir).unwrap()
    }

    #[test]
    fn multi_interface_success_is_verified_and_recorded() {
        let t = setup();
        let net = FakeNet::new();
        let targets = two(&net);
        let (plans, plan) =
            plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        assert!(plan.disruptive);
        assert_eq!(plan.impact.len(), 2);
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::Succeeded);
        assert!(r
            .results
            .iter()
            .all(|x| x.verified && x.status == "applied"));
        assert_eq!(net.addr("enfake0"), plans[0].to);
        assert!(net.is_up("enfake0"));
        let s = load(&t);
        assert_eq!(s.interfaces.len(), 2);
        assert!(s.interfaces.values().all(|r| r.phase == Phase::Applied));
        assert_eq!(s.interfaces["perm:02:00:00:00:00:01"].original_mac, mac(1));
    }

    #[test]
    fn second_interface_rejection_rolls_back_first() {
        let t = setup();
        let net = FakeNet::new();
        let targets = two(&net);
        net.0.borrow_mut().reject.insert("enfake1".into());
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::FailedRolledBack);
        assert_eq!(net.addr("enfake0"), mac(1));
        assert_eq!(net.addr("enfake1"), mac(2));
        assert!(net.is_up("enfake0") && net.is_up("enfake1"));
        assert_eq!(r.results[0].status, "rolled_back");
        assert_eq!(r.results[1].status, "rolled_back");
        let (_, err) = r.into_result();
        assert_eq!(err.unwrap().exit_code(), crate::error::exit::FAILED);
        assert!(load(&t)
            .interfaces
            .values()
            .all(|r| r.phase == Phase::RolledBack));
    }

    #[test]
    fn silently_ignored_change_is_a_failure_not_success() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("enfake0", 1, Some(1), false);
        net.0.borrow_mut().ignore.insert("enfake0".into());
        let targets = inventory(&net, &[]).unwrap();
        let (plans, plan) =
            plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        assert!(!plan.disruptive, "interface is down: nothing drops");
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::FailedRolledBack);
        assert!(r.results[0].errors[0].contains("driver did not apply"));
        assert!(!r.results.iter().any(|x| x.status == "applied"));
    }

    #[test]
    fn failed_rollback_reports_recovery_needed() {
        let t = setup();
        let net = FakeNet::new();
        let targets = two(&net);
        {
            let mut s = net.0.borrow_mut();
            s.reject.insert("enfake1".into());
            s.fail_restore_on.insert("enfake0".into());
        }
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::RecoveryNeeded);
        assert_eq!(r.results[0].status, "rollback_failed");
        let s = load(&t);
        let rec = s
            .interfaces
            .values()
            .find(|r| r.interface == "enfake0")
            .unwrap();
        assert_eq!(rec.phase, Phase::RollbackFailed);
        assert_eq!(rec.original_mac, mac(1));
        let (_, err) = r.into_result();
        assert_eq!(
            err.unwrap().exit_code(),
            crate::error::exit::RECOVERY_NEEDED
        );
    }

    #[test]
    fn unwritable_recovery_state_prevents_any_change() {
        let mut t = setup();
        std::fs::create_dir_all(t.paths.state_dir.parent().unwrap()).unwrap();
        std::fs::write(&t.paths.state_dir, b"not a dir").unwrap();
        t.paths.state_dir = t.paths.state_dir.join("x");
        let net = FakeNet::new();
        let targets = two(&net);
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        let mut store = RecoveryStore::default();
        assert!(apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom
        )
        .is_err());
        assert!(net.0.borrow().calls.is_empty());
    }

    #[test]
    fn interrupt_before_first_change_changes_nothing() {
        let t = setup();
        let net = FakeNet::new();
        let targets = two(&net);
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        let yes = || true;
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &yes),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.error.as_deref(), Some("interrupted"));
        assert!(net.0.borrow().calls.is_empty());
        assert!(matches!(
            r.into_result().1,
            Some(MacrandomError::Interrupted)
        ));
    }

    #[test]
    fn persistent_nm_original_restored_on_later_failure() {
        let t = setup();
        let net = FakeNet::new();
        let targets = two(&net);
        net.add_nm("enfake0", "uuid-a", "preserve");
        net.0.borrow_mut().reject.insert("enfake1".into());
        let (plans, plan) =
            plan_randomize(&net, &targets, RandomizeMode::FullyRandom, true).unwrap();
        assert_eq!(plan.nm_changes.len(), 1);
        assert_eq!(plan.nm_changes[0].from, "preserve");
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::FailedRolledBack);
        assert_eq!(net.nm_connection("uuid-a").unwrap().cloned_mac, "preserve");
        assert_eq!(load(&t).nm_connections["uuid-a"].phase, NmPhase::Restored);
    }

    #[test]
    fn reconnect_failure_rolls_back() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("wlfake0", 1, Some(1), true);
        net.add_nm("wlfake0", "uuid-w", "");
        {
            let mut s = net.0.borrow_mut();
            s.no_auto_reconnect.insert("wlfake0".into());
            s.nm_up_fails = true;
        }
        let targets = inventory(&net, &[]).unwrap();
        let (plans, plan) =
            plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        assert_eq!(plan.impact[0].connection_uuid.as_deref(), Some("uuid-w"));
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.contains("NetworkManager manages")));
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::FailedRolledBack);
        assert_eq!(r.results[0].reconnected, Some(false));
        assert_eq!(net.addr("wlfake0"), mac(1));
    }

    #[test]
    fn reconnect_recovers_with_explicit_activation() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("wlfake0", 1, Some(1), true);
        net.add_nm("wlfake0", "uuid-w", "preserve");
        net.0
            .borrow_mut()
            .no_auto_reconnect
            .insert("wlfake0".into());
        let targets = inventory(&net, &[]).unwrap();
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, false).unwrap();
        let mut store = load(&t);
        let r = apply_randomize(
            &ctx(&t, &net, &no),
            &mut store,
            &plans,
            RandomizeMode::FullyRandom,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::Succeeded);
        assert_eq!(r.results[0].reconnected, Some(true));
        assert!(net.0.borrow().calls.iter().any(|c| c == "nm-up uuid-w"));
    }

    #[test]
    fn restore_after_randomize_and_rename() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("enfake0", 1, Some(1), true);
        net.add_nm("enfake0", "uuid-a", "");
        let targets = inventory(&net, &[]).unwrap();
        let (plans, _) = plan_randomize(&net, &targets, RandomizeMode::FullyRandom, true).unwrap();
        let mut store = load(&t);
        let c = ctx(&t, &net, &no);
        assert_eq!(
            apply_randomize(&c, &mut store, &plans, RandomizeMode::FullyRandom)
                .unwrap()
                .outcome,
            Outcome::Succeeded
        );
        assert_eq!(
            net.nm_connection("uuid-a").unwrap().cloned_mac,
            plans[0].to.to_string()
        );
        // Device renamed (e.g. udev predictable naming) — matched by permanent MAC.
        {
            let mut s = net.0.borrow_mut();
            s.links[0].name = "enprenamed".into();
            s.devices[0].device = "enprenamed".into();
        }
        let inv = inventory(&net, &[]).unwrap();
        let key = store.find_key_for(&inv[0]).expect("matched after rename");
        let targets = vec![RestoreTarget {
            to: store.interfaces[&key].original_mac,
            key,
            iface: inv[0].clone(),
            nm_device: net.nm_devices().unwrap().into_iter().next(),
        }];
        let r = apply_restore(&c, &mut store, &targets, true).unwrap();
        assert_eq!(r.outcome, Outcome::Succeeded);
        assert_eq!(net.addr("enprenamed"), mac(1));
        assert_eq!(net.nm_connection("uuid-a").unwrap().cloned_mac, "");
        let s = load(&t);
        let rec = s.interfaces.values().next().unwrap();
        assert_eq!(rec.phase, Phase::Restored);
        assert_eq!(rec.interface, "enprenamed");
    }

    #[test]
    fn policy_set_verify_and_restore() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("wlfake0", 1, Some(1), true);
        net.add_nm("wlfake0", "uuid-w", "");
        let conn = net.nm_connection("uuid-w").unwrap();
        let plan = plan_policy(&net, &conn, "stable", true, "policy_set").unwrap();
        assert!(plan.disruptive);
        assert!(plan.impact[0].will_drop);
        let calm = plan_policy(&net, &conn, "stable", false, "policy_set").unwrap();
        assert!(!calm.disruptive);
        let c = ctx(&t, &net, &no);
        let mut store = load(&t);
        let r = apply_policy(&c, &mut store, &conn, Some(MacPolicy::Stable), true).unwrap();
        assert_eq!(r.outcome, Outcome::Succeeded);
        assert_eq!(r.device_address_check, "verified");
        assert_eq!(load(&t).nm_connections["uuid-w"].original_value, "");
        let conn2 = net.nm_connection("uuid-w").unwrap();
        let r = apply_policy(&c, &mut store, &conn2, None, false).unwrap();
        assert_eq!(r.outcome, Outcome::Succeeded);
        assert_eq!(net.nm_connection("uuid-w").unwrap().cloned_mac, "");
        assert_eq!(load(&t).nm_connections["uuid-w"].phase, NmPhase::Restored);
    }

    #[test]
    fn policy_reactivation_failure_reverts_setting() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("wlfake0", 1, Some(1), true);
        net.add_nm("wlfake0", "uuid-w", "permanent");
        net.0.borrow_mut().nm_up_fails = true;
        let conn = net.nm_connection("uuid-w").unwrap();
        let mut store = load(&t);
        let r = apply_policy(
            &ctx(&t, &net, &no),
            &mut store,
            &conn,
            Some(MacPolicy::Random),
            true,
        )
        .unwrap();
        assert_ne!(r.outcome, Outcome::Succeeded);
        assert_eq!(net.nm_connection("uuid-w").unwrap().cloned_mac, "permanent");
    }

    #[test]
    fn policy_write_not_applied_is_reported() {
        let t = setup();
        let net = FakeNet::new();
        net.add_link("wlfake0", 1, Some(1), true);
        net.add_nm("wlfake0", "uuid-w", "preserve");
        net.0.borrow_mut().nm_set_ignored = true;
        let conn = net.nm_connection("uuid-w").unwrap();
        let mut store = load(&t);
        let r = apply_policy(
            &ctx(&t, &net, &no),
            &mut store,
            &conn,
            Some(MacPolicy::Random),
            false,
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::FailedRolledBack);
        assert!(r.errors[0].contains("reports 'preserve'"));
    }
}
