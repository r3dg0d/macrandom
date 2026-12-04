use super::Env;
use crate::error::Result;
use crate::state::history::History;

pub fn cmd_history(env: &Env, limit: usize) -> Result<()> {
    let mut h = History::load(&env.paths.state_dir)?;
    let skip = h.entries.len().saturating_sub(limit);
    h.entries.drain(..skip);
    let lines: Vec<String> = h
        .entries
        .iter()
        .map(|e| {
            let what: Vec<String> = e
                .items
                .iter()
                .map(|i| {
                    format!(
                        "{}={}",
                        i.interface
                            .as_deref()
                            .or(i.connection.as_deref())
                            .unwrap_or("?"),
                        i.result
                    )
                })
                .collect();
            format!(
                "{}  {:<18} {:<20} {}",
                e.at.format("%Y-%m-%d %H:%M:%S"),
                e.operation,
                e.outcome,
                what.join(", ")
            )
        })
        .collect();
    let lines = if lines.is_empty() {
        vec!["No history.".to_string()]
    } else {
        lines
    };
    env.opts.emit_multiline(&lines, &h)
}
