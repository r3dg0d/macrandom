use super::{cmd_policy_set, cmd_randomize, Env, PolicyTarget, RandomizeArgs};
use crate::config::{Profile, ProfileAction, ProfileStore};
use crate::error::{MacrandomError, Result};
use crate::mac::RandomizeMode;
use crate::nm::MacPolicy;
use serde::Serialize;

#[derive(Serialize)]
struct ProfileList<'a> {
    schema_version: u32,
    kind: &'static str,
    profiles: &'a [Profile],
}

pub fn cmd_profile_list(env: &Env) -> Result<()> {
    let store = ProfileStore::load(&env.paths.profiles_file())?;
    let lines: Vec<String> = if store.profiles.is_empty() {
        vec!["No profiles.".into()]
    } else {
        store
            .profiles
            .iter()
            .map(|p| {
                let (target, action) = match &p.action {
                    ProfileAction::Runtime { mode } => (
                        p.interface.clone().unwrap_or_default(),
                        format!("runtime {mode}"),
                    ),
                    ProfileAction::NmPolicy { policy } => (
                        p.connection.clone().unwrap_or_default(),
                        format!("nm-policy {policy}"),
                    ),
                };
                format!(
                    "{:<20} {:<24} {}{}",
                    p.name,
                    target,
                    action,
                    if p.trusted { " (trusted)" } else { "" }
                )
            })
            .collect()
    };
    env.opts.emit_multiline(
        &lines,
        &ProfileList {
            schema_version: crate::config::PROFILES_SCHEMA_VERSION,
            kind: "profiles",
            profiles: &store.profiles,
        },
    )
}

pub struct ProfileAddArgs<'a> {
    pub name: &'a str,
    pub interface: Option<&'a str>,
    pub connection: Option<&'a str>,
    pub mode: Option<RandomizeMode>,
    pub nm_policy: Option<MacPolicy>,
    pub trusted: bool,
    pub note: Option<&'a str>,
}

pub fn cmd_profile_add(env: &Env, a: ProfileAddArgs) -> Result<()> {
    let action = match (a.mode, a.nm_policy, a.trusted) {
        (Some(_), Some(_), _) => {
            return Err(MacrandomError::Config(
                "use either --mode (runtime) or --nm-policy, not both".into(),
            ))
        }
        (Some(m), None, false) => ProfileAction::Runtime { mode: m },
        (Some(_), None, true) => {
            return Err(MacrandomError::Config(
                "--trusted applies to NetworkManager policy profiles (stable address)".into(),
            ))
        }
        (None, Some(p), trusted) => {
            if trusted && p != MacPolicy::Stable {
                return Err(MacrandomError::Config(
                    "--trusted profiles use the stable policy".into(),
                ));
            }
            ProfileAction::NmPolicy { policy: p }
        }
        (None, None, true) => ProfileAction::NmPolicy {
            policy: MacPolicy::Stable,
        },
        (None, None, false) => ProfileAction::Runtime { mode: env.cfg.mode },
    };
    let profile = Profile {
        name: a.name.to_string(),
        interface: a.interface.map(str::to_string),
        connection: a.connection.map(str::to_string),
        trusted: a.trusted,
        action,
        note: a.note.map(str::to_string),
    };
    let path = env.paths.profiles_file();
    let mut store = ProfileStore::load(&path)?;
    store.upsert(profile.clone())?;
    if env.dry_run {
        return env.opts.emit(
            &format!("[dry-run] would save profile '{}'", a.name),
            &profile,
        );
    }
    store.save(&path)?;
    env.opts
        .emit(&format!("saved profile '{}'", a.name), &profile)
}

pub fn cmd_profile_remove(env: &Env, name: &str) -> Result<()> {
    let path = env.paths.profiles_file();
    let mut store = ProfileStore::load(&path)?;
    if !store.remove(name) {
        return Err(MacrandomError::Config(format!("no profile named '{name}'")));
    }
    if !env.dry_run {
        store.save(&path)?;
    }
    let doc = serde_json::json!({"schema_version": 1, "kind": "profile_removed", "name": name, "dry_run": env.dry_run});
    env.opts.emit(&format!("removed profile '{name}'"), &doc)
}

pub fn cmd_profile_apply(env: &Env, name: &str, reconnect: bool, force: bool) -> Result<()> {
    let store = ProfileStore::load(&env.paths.profiles_file())?;
    let p = store
        .get(name)
        .cloned()
        .ok_or_else(|| MacrandomError::Config(format!("no profile named '{name}'")))?;
    match p.action {
        ProfileAction::Runtime { mode } => cmd_randomize(
            env,
            RandomizeArgs {
                iface: p.interface.as_deref(),
                all: false,
                mode,
                force,
                persistent: false,
            },
        ),
        ProfileAction::NmPolicy { policy } => cmd_policy_set(
            env,
            PolicyTarget::Connection(p.connection.as_deref().unwrap_or_default()),
            policy,
            reconnect,
        ),
    }
}
