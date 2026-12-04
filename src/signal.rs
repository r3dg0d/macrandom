//! Ctrl+C handling. Outside a critical section the process exits with 130
//! immediately; inside one (while interfaces are being changed) the flag is
//! set and the running operation rolls back before exiting.

use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static CRITICAL: AtomicBool = AtomicBool::new(false);

pub fn install() {
    let _ = ctrlc::set_handler(|| {
        INTERRUPTED.store(true, Ordering::SeqCst);
        if !CRITICAL.load(Ordering::SeqCst) {
            eprintln!("\ninterrupted");
            std::process::exit(130);
        }
        eprintln!("\ninterrupt received: finishing the current step and rolling back");
    });
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Marks a critical section for its lifetime.
pub struct Critical;

impl Critical {
    pub fn enter() -> Self {
        CRITICAL.store(true, Ordering::SeqCst);
        Critical
    }
}

impl Drop for Critical {
    fn drop(&mut self) {
        CRITICAL.store(false, Ordering::SeqCst);
    }
}
