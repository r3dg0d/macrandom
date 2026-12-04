//! Clap CLI definition.

use crate::mac::RandomizeMode;
use crate::nm::MacPolicy;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "macrandom",
    author = "r3dg0d",
    version,
    about = "Linux MAC-address management with NetworkManager awareness",
    long_about = "Randomize, verify and restore MAC addresses on networks you are authorised to use.\n\
                  Does not claim anonymity — see README for limitations.\n\n\
                  Read-only commands (list, status, history, policy show, preview, --dry-run) need no privileges.\n\
                  Runtime changes run `ip link set` and need CAP_NET_ADMIN for that command only;\n\
                  NetworkManager policy changes go through nmcli and polkit. Do not run macrandom as root\n\
                  as a whole — see README \"Privileges\"."
)]
pub struct Cli {
    /// Emit machine-readable JSON on stdout
    #[arg(long, global = true)]
    pub json: bool,

    /// Increase logging verbosity (-v, -vv)
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Suppress non-error human output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Path to config file (default: ~/.config/macrandom/config.json)
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Show the plan (commands, connections that will drop) without changing anything
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Confirm disruptive changes non-interactively
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Args)]
pub struct RandomizeOpts {
    /// Interface name (omit with --all)
    pub iface: Option<String>,

    /// All eligible (non-skipped) interfaces
    #[arg(long)]
    pub all: bool,

    /// Randomization mode
    #[arg(long, short = 'm', value_enum)]
    pub mode: Option<ModeArg>,

    /// Override default skip list
    #[arg(long)]
    pub force: bool,

    /// Also write the new address into the active NetworkManager connection
    #[arg(long, conflicts_with = "no_persistent")]
    pub persistent: bool,

    /// Do not touch NetworkManager settings (overrides config persistent_nm)
    #[arg(long)]
    pub no_persistent: bool,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List interfaces: addresses, connection and NM status, policy, recovery state
    List {
        /// Include interfaces that are skipped by default
        #[arg(long)]
        all: bool,
    },

    /// Status report (privsec.report/v1 with --json)
    Status {
        /// Include saved original MAC addresses in the output
        #[arg(long)]
        show_macs: bool,
    },

    /// Randomize the MAC address of one or all eligible interfaces (verified, rolled back on failure)
    Randomize(RandomizeOpts),

    /// Preview a randomization: commands, privileges and connections that will drop
    Preview(RandomizeOpts),

    /// Restore the saved original (or permanent) MAC address
    Restore {
        /// Interface name (omit with --all)
        iface: Option<String>,

        /// Restore every interface with a pending saved original
        #[arg(long)]
        all: bool,

        /// Override skip list
        #[arg(long)]
        force: bool,

        /// Restore the permanent hardware address instead of the saved original
        #[arg(long)]
        permanent: bool,

        /// Do not restore NetworkManager settings changed by --persistent
        #[arg(long)]
        no_clear_nm: bool,
    },

    /// Randomize while preserving the device's own vendor OUI (first 3 octets)
    Vendor {
        /// Interface name
        iface: String,

        /// Override skip list
        #[arg(long)]
        force: bool,

        /// Also write the address into the active NetworkManager connection
        #[arg(long)]
        persistent: bool,
    },

    /// NetworkManager randomized-MAC policies (cloned-mac-address)
    #[command(subcommand)]
    Policy(PolicyCmd),

    /// User-managed interface profiles
    #[command(subcommand)]
    Profile(ProfileCmd),

    /// Show operation history
    History {
        /// Maximum entries to show (newest last)
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },

    /// Generate shell completions
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: CompletionShell,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct ConnTarget {
    /// Use the connection active on this device
    #[arg(long)]
    pub device: Option<String>,
    /// Connection UUID or name
    #[arg(long)]
    pub connection: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum PolicyCmd {
    /// Show cloned-mac-address policies of active (and macrandom-managed) connections
    Show {
        /// Only this connection (UUID or name)
        #[arg(long)]
        connection: Option<String>,
    },
    /// Set a connection's policy: random, stable (stable private address), preserve, permanent
    Set {
        #[arg(value_enum)]
        policy: PolicyArg,
        #[command(flatten)]
        target: ConnTarget,
        /// Re-activate the connection now (drops it briefly; needs confirmation)
        #[arg(long)]
        reconnect: bool,
    },
    /// Put back the value saved before macrandom first changed it
    Restore {
        #[command(flatten)]
        target: ConnTarget,
        /// Re-activate the connection now
        #[arg(long)]
        reconnect: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCmd {
    /// List profiles
    List,
    /// Add or replace a profile
    Add {
        name: String,
        /// Interface for a runtime-randomization profile
        #[arg(long, conflicts_with = "connection")]
        interface: Option<String>,
        /// NetworkManager connection (UUID or name) for a policy profile
        #[arg(long)]
        connection: Option<String>,
        /// Runtime randomization mode
        #[arg(long, value_enum)]
        mode: Option<ModeArg>,
        /// NetworkManager policy
        #[arg(long, value_enum)]
        nm_policy: Option<PolicyArg>,
        /// Trusted network: use a stable private address (NM `stable`)
        #[arg(long)]
        trusted: bool,
        /// Free-form note
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove a profile
    Remove { name: String },
    /// Apply a profile (same preview/confirmation rules as randomize / policy set)
    Apply {
        name: String,
        /// For policy profiles: re-activate the connection now
        #[arg(long)]
        reconnect: bool,
        /// For runtime profiles: override the skip list
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PolicyArg {
    Random,
    Stable,
    Preserve,
    Permanent,
}

impl From<PolicyArg> for MacPolicy {
    fn from(p: PolicyArg) -> Self {
        match p {
            PolicyArg::Random => MacPolicy::Random,
            PolicyArg::Stable => MacPolicy::Stable,
            PolicyArg::Preserve => MacPolicy::Preserve,
            PolicyArg::Permanent => MacPolicy::Permanent,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum, Default)]
pub enum ModeArg {
    #[default]
    Random,
    Local,
    Vendor,
}

impl From<ModeArg> for RandomizeMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Random => RandomizeMode::FullyRandom,
            ModeArg::Local => RandomizeMode::LocallyAdministered,
            ModeArg::Vendor => RandomizeMode::VendorPreserving,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for clap_complete::Shell {
    fn from(s: CompletionShell) -> Self {
        match s {
            CompletionShell::Bash => clap_complete::Shell::Bash,
            CompletionShell::Zsh => clap_complete::Shell::Zsh,
            CompletionShell::Fish => clap_complete::Shell::Fish,
        }
    }
}
