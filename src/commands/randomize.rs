use super::{confirm, emit_plan, record_history, Env};
use crate::engine::{self, apply_randomize, plan_randomize, Ctx, OpReport};
use crate::error::{MacrandomError, Result};
use crate::iface::Interface;
use crate::mac::RandomizeMode;
use crate::state::fsutil;
use crate::state::history::HistoryItem;
use crate::state::recovery::RecoveryStore;

pub struct RandomizeArgs<'a> {
    pub iface: Option<&'a str>,
    pub all: bool,
    pub mode: RandomizeMode,
    pub force: bool,
    pub persistent: bool,
}

fn select_targets(env: &Env, args: &RandomizeArgs) -> Result<Vec<Interface>> {
    match (args.iface, args.all) {
        (None, false) => Err(MacrandomError::Config(
            "specify an interface or --all".into(),
        )),
        (Some(_), true) => Err(MacrandomError::Config(
            "specify either an interface or --all, not both".into(),
        )),
        (None, true) => Ok(engine::inventory(env.ops, &env.cfg.extra_skip)?
            .into_iter()
            .filter(|i| args.force || !i.skipped_by_default)
            .filter(|i| i.current_mac.is_some_and(|m| m.as_bytes() != &[0; 6]))
            .collect()),
        (Some(name), false) => {
            let iface = engine::inventory(env.ops, &env.cfg.extra_skip)?
                .into_iter()
                .find(|i| i.name == name)
                .ok_or_else(|| MacrandomError::InterfaceNotFound(name.to_string()))?;
            if iface.skipped_by_default && !args.force {
                return Err(MacrandomError::SkippedByDefault(name.to_string()));
            }
            Ok(vec![iface])
        }
    }
}

pub fn cmd_randomize(env: &Env, args: RandomizeArgs<'_>) -> Result<()> {
    let targets = select_targets(env, &args)?;
    if targets.is_empty() {
        let report = OpReport {
            schema_version: engine::OUTPUT_SCHEMA_VERSION,
            kind: if env.dry_run { "plan" } else { "result" },
            operation: "randomize".into(),
            operation_id: engine::new_operation_id(),
            outcome: engine::Outcome::Succeeded,
            dry_run: env.dry_run,
            results: vec![],
            error: None,
        };
        return env
            .opts
            .emit("No eligible interfaces to randomize.", &report);
    }

    let (plans, plan) = plan_randomize(env.ops, &targets, args.mode, args.persistent)?;
    if env.dry_run {
        return emit_plan(env, &plan);
    }

    // Take the lock before confirming so the preview matches what is applied.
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
    let report = {
        let _critical = crate::signal::Critical::enter();
        apply_randomize(&ctx, &mut store, &plans, args.mode)?
    };
    record_history(
        env,
        &ctx.op_id,
        "randomize",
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
            let mut line = format!(
                "{}: {} -> {} ({}) [{}]",
                r.interface,
                r.old_mac.as_deref().unwrap_or("?"),
                r.new_mac,
                r.mode,
                r.status
            );
            if r.persistent_nm {
                line.push_str(" [NM persistent]");
            }
            if r.reconnected == Some(false) {
                line.push_str(" [not reconnected]");
            }
            println!("{line}");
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
