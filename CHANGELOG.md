# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] - 2026-12-09

### Security

- On aarch64, state files (originals, history, policy backups) were opened
  without symlink protection: `O_NOFOLLOW` was hard-coded with its x86-64
  value. The `lstat` pre-check still refused plain symlinks, but a symlink
  swapped in between the check and the open was followed. Now
  `libc::O_NOFOLLOW`, with a direct test; CI tests on ARM64.
- Update serde_json to 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  RUSTSEC-2026-0659) and serde to 1.0.230. Lockfile-only change.

### Breaking changes

- `status --json` is now a `privsec.report/v1` envelope. The previous
  top-level keys `backend`, `network_manager`, `systemd_networkd`, `paths`
  and `saved_originals` are kept (opsec-check reads `backend` and
  `saved_originals`), but `saved_originals[]` no longer contains MAC
  addresses unless `--show-macs` is given (`original_mac`, `last_randomized_to`);
  entries gain `phase`, `needs_attention`, `identity`, `device_present`.
  `paths` gains `state_dir`.
- Disruptive changes (taking an up link down, re-activating a connection)
  require confirmation: interactive prompt, or `--yes`; non-interactive runs
  without `--yes` exit 3 after printing the plan.
- `persistent_nm` now defaults to `false`: `randomize` no longer writes the
  NetworkManager connection unless `--persistent` or the config key is set.
- `restore` puts the NetworkManager `cloned-mac-address` back to the value
  recorded before macrandom changed it, instead of forcing `permanent`.
- Recovery data moved to `$XDG_STATE_HOME/macrandom/recovery.json`
  (`schema_version` 2). An existing `~/.local/share/macrandom/original_macs.json`
  is migrated automatically and left untouched.
- Interface data now comes from `ip -j -d link show` (iproute2 JSON) instead
  of reading `/sys/class/net` directly; missing `ip` exits 2.
- Exit codes: 2 also covers a missing required program; 3 also covers
  unconfirmed changes; 7 also covers changes that were not applied (and were
  rolled back); new 8 (lock conflict) and 9 (recovery needed).
- `list --json` gains `schema_version`, `kind`, `backend` and many interface
  fields (all previous keys kept).
- Config files reject unknown keys; `rust-version` is now 1.89.

### Added

- Read-back verification of every MAC change; driver rejection or silent
  non-application is reported as a failure, never success.
- Multi-interface rollback with verification; Ctrl+C during a change rolls
  back before exiting 130.
- Exclusive `flock` operation lock (exit 8 on conflict).
- Recovery records written before any change, atomically, 0600, keyed by
  permanent MAC / bus position / name so renamed and re-plugged devices are
  matched and different devices reusing a name are not.
- Reconnect check for NetworkManager-connected devices with one explicit
  re-activation attempt; failure rolls back.
- `policy show|set|restore`: NetworkManager `random`/`stable`/`preserve`/
  `permanent` cloned-MAC policies with preview, original-value recording,
  read-back and optional `--reconnect` with device-address verification.
- `profile list|add|remove|apply`: user profiles (runtime or NM policy;
  `--trusted` = stable private address).
- `restore --all`, `restore --permanent`.
- `preview` subcommand and plan output for `--dry-run` (commands, privileged
  and polkit commands, connections that will drop, warnings).
- Operation history with retention (`history_max_entries`,
  `history_max_age_days`); MACs omitted unless `history_record_macs`.
- `privilege_helper` config to prefix only the `ip link set` calls.
- Bounded subprocesses (argv, closed stdin, timeout, output cap, kill+reap).
- JSON error document on failures under `--json`.
- `docs/json.md` (widget/script JSON) and `docs/systemd-networkd.md`
  (persistence findings; not implemented).
- Fake `ip`/`nmcli`/`ethtool`/`systemctl` end-to-end tests and an in-memory
  fake for partial-failure regression tests.

### Fixed

- Permanent MAC no longer falls back to the current address (which made
  randomized addresses look "permanent").
- Earlier interfaces were left changed when a later one failed.
- Recovery and config files are no longer followed through symlinks.

## [0.1.0] - 2026-09-21

### Added

- Initial release of `macrandom`
- Commands: `list`, `status`, `randomize`, `restore`, `vendor`, `completions`
- MAC modes: fully random (locally administered), vendor-preserving (OUI keep)
- Interface classification (Wi-Fi, Ethernet, VPN, container, bridge, …)
- Default skip list for loopback / WireGuard / Mullvad / Tailscale / Docker / etc.
- NetworkManager awareness (`nmcli` cloned-mac-address for persistence)
- systemd-networkd detection
- XDG paths for config / cache / data; originals saved under data dir
- Global flags: `--json`, `--verbose`, `--quiet`, `--config`, `--dry-run`
- Bash / Zsh / Fish completions via `clap_complete`
- Nix flake (`package` + `devShell`)
- GitHub Actions CI (fmt, clippy, test, build)
