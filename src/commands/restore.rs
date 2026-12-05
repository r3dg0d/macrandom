use super::{confirm, emit_plan, record_history, Env};
use crate::engine::{self, apply_restore, nm_devices, plan_restore, Ctx, RestoreTarget};
use crate::error::{MacrandomError, Result};
use crate::state::fsutil;
use crate::state::history::HistoryItem;
use crate::state::recovery::{NmPhase, Phase, RecoveryStore};

pub struct RestoreArgs<'a> {
    pub iface: Option<&'a str>,
    pub all: bool,
    pub force: bool,
    pub clear_nm: bool,
    /// Restore the permanent hardware address instead of the saved original.
    pub permanent: bool,
}

pub fn cmd_restore(env: &Env, args: RestoreArgs<'_>) -> Result<()> {
    if args.iface.is_some() == args.all {
        return Err(MacrandomError::Config(
            "specify an interface or --all (not both)".into(),
        ));
    }
    let store = RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir)?;
    let inv = engine::inventory(env.ops, &env.cfg.extra_skip)?;
    let nm = nm_devices(env.ops);
    let mut targets = vec![];
    let mut warnings = vec![];

    let mut push = |iface: &crate::iface::Interface, key: String| -> Result<()> {
        let rec = &store.interfaces[&key];
        let to = if args.permanent {
            iface.permanent_mac.ok_or_else(|| {
                MacrandomError::NoSavedOriginal(format!(
                    "{}: permanent hardware address is unknown",
                    iface.name
                ))
            })?
        } else {
            rec.original_mac
        };
        targets.push(RestoreTarget {
            key,
            iface: iface.clone(),
            to,
            nm_device: nm
                .as_ref()
                .and_then(|d| d.iter().find(|d| d.device == iface.name).cloned()),
        });
        Ok(())
    };

    if let Some(name) = args.iface {
        match inv.iter().find(|i| i.name == name) {
            Some(iface) => {
                if iface.skipped_by_default && !args.force {
                    return Err(MacrandomError::SkippedByDefault(name.to_string()));
                }
                let key = store
                    .find_key_for(iface)
                    .ok_or_else(|| MacrandomError::NoSavedOriginal(name.to_string()))?;
                push(iface, key)?;
            }
            None => {
                if store.interfaces.values().any(|r| r.interface == name) {
                    return Err(MacrandomError::InterfaceNotFound(format!(
                        "{name} (a recovery record exists but the device is not present; reconnect it and retry)"
                    )));
                }
                return Err(MacrandomError::InterfaceNotFound(name.to_string()));
            }
        }
    } else {
        for rec in store.interfaces.values() {
            let live = inv
                .iter()
                .find(|i| store.find_key_for(i).as_deref() == Some(rec.key.as_str()));
            match live {
                Some(iface) => {
                    let pending =
                        rec.phase != Phase::Restored || iface.current_mac != Some(rec.original_mac);
                    if pending {
                        push(iface, rec.key.clone())?;
                    }
                }
                None => warnings.push(format!(
                    "{}: device not present; its record is kept",
                    rec.interface
                )),
            }
        }
    }

    let nm_list: Vec<(String, String, String, String)> = if args.clear_nm {
        let keys: Vec<&str> = targets.iter().map(|t| t.key.as_str()).collect();
        store
            .nm_connections
            .values()
            .filter(|n| {
                n.phase != NmPhase::Restored
                    && n.device_key.as_deref().is_some_and(|k| keys.contains(&k))
            })
            .map(|n| {
                (
                    n.uuid.clone(),
                    n.connection_id.clone(),
                    n.setting_key.clone(),
                    n.original_value.clone(),
                )
            })
            .collect()
    } else {
        vec![]
    };
    let mut plan = plan_restore(env.ops, &targets, &nm_list);
    plan.warnings.extend(warnings);
    if env.dry_run {
        return emit_plan(env, &plan);
    }
    if targets.is_empty() {
        let doc = serde_json::json!({
            "schema_version": engine::OUTPUT_SCHEMA_VERSION,
            "kind": "result", "operation": "restore", "outcome": "succeeded",
            "dry_run": false, "results": [], "warnings": plan.warnings,
        });
        return env.opts.emit("Nothing to restore.", &doc);
    }

    let _lock = fsutil::try_lock(&env.paths.lock_file())?;
    confirm(env, &plan)?;
    // Re-load under the lock.
    let mut store = RecoveryStore::load(&env.paths.state_dir, &env.paths.data_dir)?;
    let ctx = Ctx {
        ops: env.ops,
        paths: env.paths,
        cfg: env.cfg,
        op_id: engine::new_operation_id(),
        interrupted: env.interrupted,
    };
    let report = {
        let _critical = crate::signal::Critical::enter();
        apply_restore(&ctx, &mut store, &targets, args.clear_nm)?
    };
    record_history(
        env,
        &ctx.op_id,
        if args.permanent {
            "restore_permanent"
        } else {
            "restore"
        },
        report.outcome.as_str(),
        report
            .results
            .iter()
            .map(|r| HistoryItem {
                interface: Some(r.interface.clone()),
                connection: None,
                result: r.status.clone(),
                from: r.old_mac.clone(),
                to: Some(r.new_mac.clone()),
            })
            .collect(),
        report.error.clone(),
    );
    let (report, err) = report.into_result();
    if env.opts.json {
        env.opts.print_json(&report)?;
    } else if !env.opts.quiet {
        for r in &report.results {
            println!(
                "{}: restored to {} [{}]{}",
                r.interface,
                r.new_mac,
                r.status,
                if r.persistent_nm {
                    " [NM setting restored]"
                } else {
                    ""
                }
            );
            for e in &r.errors {
                println!("  {e}");
            }
        }
    }
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
