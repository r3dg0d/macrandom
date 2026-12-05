//! Error types and documented exit codes for macrandom.

use std::path::PathBuf;
use thiserror::Error;

/// Documented process exit codes (see README "Exit codes").
pub mod exit {
    pub const SUCCESS: i32 = 0;
    pub const GENERAL: i32 = 1;
    /// Usage error, interface not found, or required program missing.
    pub const USAGE: i32 = 2;
    /// Refused: skipped by default, or a disruptive change was not confirmed.
    pub const REFUSED: i32 = 3;
    /// Permission denied (needs CAP_NET_ADMIN or a NetworkManager polkit grant).
    pub const PERMISSION: i32 = 4;
    /// No saved original MAC / NetworkManager setting to restore.
    pub const NO_SAVED: i32 = 5;
    /// Invalid input, config or state file.
    pub const INVALID: i32 = 6;
    /// External command or I/O failure, or a requested change was not applied
    /// (driver rejection / read-back mismatch). Prior state was restored and
    /// verified.
    pub const FAILED: i32 = 7;
    /// Another macrandom operation holds the lock.
    pub const LOCKED: i32 = 8;
    /// Rollback or restore could not be completed or verified; the recovery
    /// record was kept and manual attention is needed.
    pub const RECOVERY_NEEDED: i32 = 9;
    pub const INTERRUPTED: i32 = 130;
}

/// Application-level errors with actionable messages.
#[derive(Debug, Error)]
pub enum MacrandomError {
    #[error("interface not found: {0}")]
    InterfaceNotFound(String),

    #[error("interface '{0}' is in the default skip list (use --force to override)")]
    SkippedByDefault(String),

    #[error("permission denied running '{0}' (runtime link changes need CAP_NET_ADMIN; NetworkManager changes need polkit authorisation — see README \"Privileges\")")]
    PermissionDenied(String),

    #[error("required program not found: {0}")]
    DependencyMissing(String),

    #[error("failed to run '{cmd}': {source}")]
    CommandFailed {
        cmd: String,
        #[source]
        source: std::io::Error,
    },

    #[error("command '{cmd}' exited {status}: {stderr}")]
    CommandExit {
        cmd: String,
        status: i32,
        stderr: String,
    },

    #[error("command '{cmd}' timed out after {secs}s")]
    Timeout { cmd: String, secs: u64 },

    #[error("invalid MAC address: {0}")]
    InvalidMac(String),

    #[error("no saved original for '{0}'")]
    NoSavedOriginal(String),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("config error: {0}")]
    Config(String),

    #[error("state file error: {0}")]
    State(String),

    #[error("another macrandom operation is in progress (lock held on {0})")]
    LockConflict(PathBuf),

    #[error("{0}")]
    NotConfirmed(String),

    #[error("change not applied: {0}")]
    NotApplied(String),

    #[error("recovery needed: {0}")]
    RecoveryNeeded(String),

    #[error("interrupted")]
    Interrupted,

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, MacrandomError>;

impl MacrandomError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::InterfaceNotFound(_) | Self::DependencyMissing(_) => exit::USAGE,
            Self::SkippedByDefault(_) | Self::NotConfirmed(_) => exit::REFUSED,
            Self::PermissionDenied(_) => exit::PERMISSION,
            Self::NoSavedOriginal(_) => exit::NO_SAVED,
            Self::InvalidMac(_) | Self::Config(_) | Self::State(_) => exit::INVALID,
            Self::CommandFailed { .. }
            | Self::CommandExit { .. }
            | Self::Timeout { .. }
            | Self::Io { .. }
            | Self::NotApplied(_) => exit::FAILED,
            Self::LockConflict(_) => exit::LOCKED,
            Self::RecoveryNeeded(_) => exit::RECOVERY_NEEDED,
            Self::Interrupted => exit::INTERRUPTED,
            Self::Json(_) | Self::Other(_) => exit::GENERAL,
        }
    }

    /// Stable machine-readable code for JSON error documents.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InterfaceNotFound(_) => "interface_not_found",
            Self::SkippedByDefault(_) => "skipped_by_default",
            Self::PermissionDenied(_) => "permission_denied",
            Self::DependencyMissing(_) => "dependency_missing",
            Self::CommandFailed { .. } => "command_failed",
            Self::CommandExit { .. } => "command_exit",
            Self::Timeout { .. } => "timeout",
            Self::InvalidMac(_) => "invalid_mac",
            Self::NoSavedOriginal(_) => "no_saved_original",
            Self::Io { .. } => "io",
            Self::Json(_) => "json",
            Self::Config(_) => "config",
            Self::State(_) => "state",
            Self::LockConflict(_) => "lock_conflict",
            Self::NotConfirmed(_) => "not_confirmed",
            Self::NotApplied(_) => "not_applied",
            Self::RecoveryNeeded(_) => "recovery_needed",
            Self::Interrupted => "interrupted",
            Self::Other(_) => "other",
        }
    }
}
