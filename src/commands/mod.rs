//! Subcommand implementations.

mod history;
mod list;
mod policy;
mod profile;
mod randomize;
mod restore;
mod status;

pub use history::cmd_history;
pub use list::cmd_list;
pub use policy::{cmd_policy_restore, cmd_policy_set, cmd_policy_show, PolicyTarget};
pub use profile::{
    cmd_profile_add, cmd_profile_apply, cmd_profile_list, cmd_profile_remove, ProfileAddArgs,
};
pub use randomize::{cmd_randomize, RandomizeArgs};
pub use restore::{cmd_restore, RestoreArgs};
pub use status::cmd_status;

use crate::config::{Config, Paths};
use crate::engine::Plan;
use crate::error::{MacrandomError, Result};
use crate::output::OutputOpts;
use crate::state::history::{History, HistoryEntry, HistoryItem};
use crate::system::NetOps;
use serde::Serialize;
use std::io::{BufRead, IsTerminal, Write};

/// Everything a command needs from the process.
pub struct Env<'a> {
    pub opts: OutputOpts,
    pub paths: &'a Paths,
    pub cfg: &'a Config,
    pub ops: &'a dyn NetOps,
    pub dry_run: bool,
    pub yes: bool,
    pub interrupted: &'a dyn Fn() -> bool,
}

#[derive(Serialize)]
struct PlanDoc<'a> {
    #[serde(flatten)]
    plan: &'a Plan,
    dry_run: bool,
    /// `preview` for --dry-run, `not_confirmed` when refused.
    outcome: &'a str,
}

/// Print a plan for --dry-run (stdout) and return.
pub fn emit_plan(env: &Env, plan: &Plan) -> Result<()> {
    if env.opts.json {
        env.opts.print_json(&PlanDoc {
            plan,
            dry_run: true,
            outcome: "preview",
        })
    } else {
        if !env.opts.quiet {
            for l in plan.human_lines() {
                println!("[dry-run] {l}");
            }
            println!("[dry-run] nothing was changed");
        }
        Ok(())
    }
}

/// Ask for confirmation of a disruptive plan unless `--yes` was given.
/// Non-interactive callers without `--yes` are refused (exit 3) after the
/// plan has been shown.
pub fn confirm(env: &Env, plan: &Plan) -> Result<()> {
    if !plan.disruptive || env.yes {
        return Ok(());
    }
    let interactive = !env.opts.json && std::io::stdin().is_terminal();
    if !interactive {
        if env.opts.json {
            env.opts.print_json(&PlanDoc {
                plan,
                dry_run: false,
                outcome: "not_confirmed",
            })?;
        } else {
            for l in plan.human_lines() {
                eprintln!("{l}");
            }
        }
        return Err(MacrandomError::NotConfirmed(
            "this change interrupts network connections; re-run with --yes to confirm (or --dry-run to preview)".into(),
        ));
    }
    let mut err = std::io::stderr();
    for l in plan.human_lines() {
        let _ = writeln!(err, "{l}");
    }
    let _ = write!(err, "Proceed? [y/N] ");
    let _ = err.flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| MacrandomError::Other(format!("reading confirmation: {e}")))?;
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(MacrandomError::NotConfirmed("not confirmed".into()))
    }
}

/// Append to the operation history; failures are logged, not fatal.
pub fn record_history(
    env: &Env,
    op_id: &str,
    operation: &str,
    outcome: &str,
    items: Vec<HistoryItem>,
    message: Option<String>,
) {
    let items = if env.cfg.history_record_macs {
        items
    } else {
        items
            .into_iter()
            .map(|mut i| {
                i.from = None;
                i.to = None;
                i
            })
            .collect()
    };
    let entry = HistoryEntry {
        operation_id: op_id.to_string(),
        at: chrono::Utc::now(),
        operation: operation.to_string(),
        outcome: outcome.to_string(),
        items,
        message,
    };
    if let Err(e) = History::append(
        &env.paths.state_dir,
        entry,
        env.cfg.history_max_entries,
        env.cfg.history_max_age_days,
    ) {
        tracing::warn!("could not record history: {e}");
    }
}
