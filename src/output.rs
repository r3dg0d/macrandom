//! Human and JSON output helpers.
//!
//! JSON goes to stdout as one complete document; human text for mutating
//! commands' previews and prompts goes to stderr.

use serde::Serialize;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static JSON_PRINTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy)]
pub struct OutputOpts {
    pub json: bool,
    pub quiet: bool,
}

impl OutputOpts {
    pub fn print_human(&self, msg: &str) {
        if !self.json && !self.quiet {
            println!("{msg}");
        }
    }

    pub fn print_json<T: Serialize>(&self, value: &T) -> crate::error::Result<()> {
        if self.json {
            let text = serde_json::to_string_pretty(value)?;
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{text}");
            JSON_PRINTED.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    pub fn emit<T: Serialize>(&self, human: &str, value: &T) -> crate::error::Result<()> {
        if self.json {
            self.print_json(value)?;
        } else if !self.quiet {
            println!("{human}");
        }
        Ok(())
    }

    pub fn emit_multiline<T: Serialize>(
        &self,
        lines: &[String],
        value: &T,
    ) -> crate::error::Result<()> {
        if self.json {
            self.print_json(value)?;
        } else if !self.quiet {
            for line in lines {
                println!("{line}");
            }
        }
        Ok(())
    }
}

/// True once a JSON document has been written to stdout.
pub fn json_printed() -> bool {
    JSON_PRINTED.load(Ordering::SeqCst)
}

pub fn stderr_error(err: &dyn std::fmt::Display) {
    let _ = writeln!(io::stderr(), "error: {err}");
}

/// Complete JSON error document for `--json` when nothing else was printed.
pub fn json_error(err: &crate::error::MacrandomError) {
    let doc = serde_json::json!({
        "schema_version": crate::engine::OUTPUT_SCHEMA_VERSION,
        "kind": "error",
        "error": {
            "code": err.code(),
            "exit_code": err.exit_code(),
            "message": err.to_string(),
        }
    });
    if let Ok(text) = serde_json::to_string_pretty(&doc) {
        println!("{text}");
    }
}
