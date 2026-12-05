//! macrandom CLI entry point.

use clap::{CommandFactory, Parser};
use clap_complete::generate;
use macrandom::cli::{Cli, Commands, ConnTarget, PolicyCmd, ProfileCmd, RandomizeOpts};
use macrandom::commands::{self, Env, PolicyTarget, ProfileAddArgs, RandomizeArgs, RestoreArgs};
use macrandom::config::{Config, Paths};
use macrandom::error::MacrandomError;
use macrandom::output::{json_error, json_printed, stderr_error, OutputOpts};
use macrandom::system::RealSystem;
use std::io;
use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.verbose, cli.quiet);
    macrandom::signal::install();
    let json = cli.json;
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json && !json_printed() {
                json_error(&e);
            }
            stderr_error(&e);
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn init_logging(verbose: u8, quiet: bool) {
    let level = if quiet {
        "error"
    } else {
        match verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        }
    };
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("macrandom={level},warn")));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_target(false)
        .try_init();
}

fn randomize_args<'a>(o: &'a RandomizeOpts, cfg: &Config) -> RandomizeArgs<'a> {
    RandomizeArgs {
        iface: o.iface.as_deref(),
        all: o.all,
        mode: o.mode.map(Into::into).unwrap_or(cfg.mode),
        force: o.force,
        persistent: !o.no_persistent && (o.persistent || cfg.persistent_nm),
    }
}

fn target(t: &ConnTarget) -> PolicyTarget<'_> {
    match (&t.device, &t.connection) {
        (Some(d), _) => PolicyTarget::Device(d),
        (None, Some(c)) => PolicyTarget::Connection(c),
        (None, None) => unreachable!("clap group requires one"),
    }
}

fn run(cli: Cli) -> Result<(), MacrandomError> {
    if let Commands::Completions { shell } = cli.command {
        let mut cmd = Cli::command();
        let name = cmd.get_name().to_string();
        generate(
            clap_complete::Shell::from(shell),
            &mut cmd,
            name,
            &mut io::stdout(),
        );
        return Ok(());
    }

    let mut paths = Paths::xdg()?;
    if let Some(p) = &cli.config {
        paths.config_file = p.clone();
    }
    let cfg = Config::load(&paths.config_file)?;
    let ops = RealSystem::new(cfg.command_timeout_secs, cfg.privilege_helper.clone());
    let interrupted = macrandom::signal::interrupted;
    let env = Env {
        opts: OutputOpts {
            json: cli.json,
            quiet: cli.quiet,
        },
        paths: &paths,
        cfg: &cfg,
        ops: &ops,
        dry_run: cli.dry_run,
        yes: cli.yes,
        interrupted: &interrupted,
    };

    match &cli.command {
        Commands::List { all } => commands::cmd_list(&env, *all),
        Commands::Status { show_macs } => commands::cmd_status(&env, *show_macs),
        Commands::Randomize(o) => commands::cmd_randomize(&env, randomize_args(o, &cfg)),
        Commands::Preview(o) => {
            let env = Env {
                dry_run: true,
                ..env
            };
            commands::cmd_randomize(&env, randomize_args(o, &cfg))
        }
        Commands::Restore {
            iface,
            all,
            force,
            permanent,
            no_clear_nm,
        } => commands::cmd_restore(
            &env,
            RestoreArgs {
                iface: iface.as_deref(),
                all: *all,
                force: *force,
                clear_nm: !no_clear_nm,
                permanent: *permanent,
            },
        ),
        Commands::Vendor {
            iface,
            force,
            persistent,
        } => commands::cmd_randomize(
            &env,
            RandomizeArgs {
                iface: Some(iface),
                all: false,
                mode: macrandom::RandomizeMode::VendorPreserving,
                force: *force,
                persistent: *persistent || cfg.persistent_nm,
            },
        ),
        Commands::Policy(PolicyCmd::Show { connection }) => {
            commands::cmd_policy_show(&env, connection.as_deref())
        }
        Commands::Policy(PolicyCmd::Set {
            policy,
            target: t,
            reconnect,
        }) => commands::cmd_policy_set(&env, target(t), (*policy).into(), *reconnect),
        Commands::Policy(PolicyCmd::Restore {
            target: t,
            reconnect,
        }) => commands::cmd_policy_restore(&env, target(t), *reconnect),
        Commands::Profile(ProfileCmd::List) => commands::cmd_profile_list(&env),
        Commands::Profile(ProfileCmd::Add {
            name,
            interface,
            connection,
            mode,
            nm_policy,
            trusted,
            note,
        }) => commands::cmd_profile_add(
            &env,
            ProfileAddArgs {
                name,
                interface: interface.as_deref(),
                connection: connection.as_deref(),
                mode: mode.map(Into::into),
                nm_policy: nm_policy.map(Into::into),
                trusted: *trusted,
                note: note.as_deref(),
            },
        ),
        Commands::Profile(ProfileCmd::Remove { name }) => commands::cmd_profile_remove(&env, name),
        Commands::Profile(ProfileCmd::Apply {
            name,
            reconnect,
            force,
        }) => commands::cmd_profile_apply(&env, name, *reconnect, *force),
        Commands::History { limit } => commands::cmd_history(&env, *limit),
        Commands::Completions { .. } => unreachable!(),
    }
}
