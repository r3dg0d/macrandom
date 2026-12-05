# macrandom

**Linux MAC-address management with NetworkManager awareness: verified changes, rollback and recovery.**

Honest OPSEC tooling. It changes the link-layer address your NIC presents on the
wire. It does **not** make you anonymous.

[![CI](https://github.com/r3dg0d/macrandom/actions/workflows/ci.yml/badge.svg)](https://github.com/r3dg0d/macrandom/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

## What this is

`macrandom` is a Rust CLI for managing MAC addresses on networks you are
authorised to use:

- Lists interfaces with current / permanent / saved-original addresses,
  connection and NetworkManager status, MAC policy and recovery state
- Randomizes addresses at runtime (random locally-administered by default)
  and **verifies** each change by reading it back; a mismatch is a failure
- Rolls back every interface already changed if a later one fails, then
  verifies the rollback
- Records originals **before** any change (atomic, mode 0600), keyed by the
  device's permanent MAC / bus position so renames and re-plugs are handled
- Manages NetworkManager `wifi.cloned-mac-address` / `ethernet.cloned-mac-address`
  policies (`random`, `stable`, `preserve`, `permanent`) with preview and
  restore of the original value
- Previews impact (`--dry-run` / `preview`: commands, privileges, which
  connections will drop) and asks for confirmation (`--yes` for scripts)
- Keeps an operation history, user profiles, and an exclusive operation lock
- Skips VPN / container / bridge / loopback interfaces by default

It does not set arbitrary or copied addresses of other devices, and it is not
a tool for evading network access controls or bans.

## What this is not

Changing a MAC address **does not** hide you from:

| Vector | Why MAC randomization does not help |
| ------ | ----------------------------------- |
| Wi-Fi SSID / BSSID association | Access points and probe history still identify devices |
| DHCP client identifiers / lease history | Often stable across MAC changes unless also randomized |
| TLS / browser fingerprinting | Completely orthogonal to L2 addressing |
| Account logins, cookies, apps | Identity lives above the MAC |
| Traffic correlation / timing | Still the same host and routes |
| ISP / upstream Layer-3 identity | Your IP and account are unchanged |
| Hardware radiometrics | Some research can fingerprint radios regardless of MAC |

## Requirements

- Linux with iproute2 (`ip -j`, JSON output)
- Optional: `nmcli` (NetworkManager), `ethtool` (permanent MAC on drivers
  where iproute2/sysfs do not reveal it), `systemctl` (networkd detection)

## Privileges

Do not run macrandom as root as a whole. It needs privilege for exactly these
commands, and only when it changes something:

| command | needs | used by |
|---|---|---|
| `ip link set dev <if> down` | CAP_NET_ADMIN | randomize, vendor, restore, profile apply (runtime) |
| `ip link set dev <if> address <mac>` | CAP_NET_ADMIN | same |
| `ip link set dev <if> up` | CAP_NET_ADMIN | same |
| `nmcli connection modify <uuid> <setting> <value>` | polkit `org.freedesktop.NetworkManager.settings.modify.system` (or `.own`) | policy set/restore, `--persistent` |
| `nmcli connection up <uuid>` | polkit `org.freedesktop.NetworkManager.network-control` | `--reconnect`, reconnect recovery |

macrandom never runs `sudo`/`pkexec` itself, never passes `nmcli --ask`, and
calls `systemctl` only as `systemctl --no-ask-password is-active …`. Read-only
commands make no privileged or polkit-gated calls. For `policy set/restore`,
`--persistent` and `--reconnect`, NetworkManager checks polkit; if your user is
not already authorised, your desktop's polkit agent may ask for a password —
these commands are only run when you request them (preview first with
`--dry-run`).

Everything else (`list`, `status`, `history`, `policy show`, `profile list`,
`preview`, `--dry-run`) is read-only and unprivileged. Every plan lists the
exact privileged and polkit commands it will run.

To keep macrandom unprivileged, set `privilege_helper` (see config) so only the
`ip link set` calls are prefixed, e.g. `["sudo", "-n"]`, with a sudoers rule
restricted to `ip link set dev * down|up|address *`. Note that sudoers `*`
also matches spaces, so prefer a wrapper script that validates its arguments
if you allow this for untrusted users. `pkexec` or `doas -n` work the same
way. NetworkManager policy changes normally need no root in an active local
session.

If you do run it with `sudo`, `sudo` usually resets `HOME`/XDG variables, so
records go to root's state directory; use the same invocation for `restore`.

## Install

```bash
cargo install --path .
# or
nix build && ./result/bin/macrandom --help
```

## Quick start

```bash
macrandom list                          # interfaces, policies, recovery state
macrandom status                        # report (privsec.report/v1 with --json)
macrandom preview wlan0                 # what would change, what drops
macrandom randomize wlan0               # asks before dropping connections
macrandom --yes randomize --all         # scripts: confirm non-interactively
macrandom restore wlan0                 # saved original (verified)
macrandom restore wlan0 --permanent     # hardware address
macrandom restore --all

# NetworkManager policies (persistent, per connection)
macrandom policy show
macrandom policy set random --device wlan0
macrandom policy set stable --connection "<uuid or name>"   # stable private address
macrandom --yes policy set random --device wlan0 --reconnect # apply now (drops briefly)
macrandom policy restore --device wlan0

# Profiles
macrandom profile add home --connection "<uuid>" --trusted   # NM stable
macrandom profile add lab --interface eth1 --mode local      # runtime
macrandom profile apply home
macrandom history
```

## Commands

| Command | Description |
| ------- | ----------- |
| `list [--all]` | Interfaces with addresses, status, NM policy, recovery state |
| `status [--show-macs]` | Backend, recovery, per-interface findings |
| `randomize <if> \| --all [--mode] [--force] [--persistent\|--no-persistent]` | Verified runtime change with rollback |
| `preview <if> \| --all` | Same as `--dry-run randomize` |
| `vendor <if>` | Randomize keeping the device's own OUI (see limitations) |
| `restore <if> \| --all [--permanent] [--no-clear-nm]` | Restore saved original or permanent address |
| `policy show [--connection C]` | NM cloned-mac-address of active / managed connections |
| `policy set <random\|stable\|preserve\|permanent> (--device D\|--connection C) [--reconnect]` | Set NM policy, original recorded first |
| `policy restore (--device D\|--connection C) [--reconnect]` | Put back the recorded original value |
| `profile list\|add\|remove\|apply` | User profiles (config dir, 0600) |
| `history [--limit N]` | Operation history |
| `completions <bash\|zsh\|fish>` | Shell completions |

Global flags: `--json`, `--verbose/-v`, `--quiet/-q`, `--config PATH`,
`--dry-run`, `--yes/-y`.

### Confirmation

A change is *disruptive* when it takes an up link down (open connections
drop) or re-activates an NM connection. Disruptive changes print the plan and
ask `Proceed? [y/N]` on a terminal; without a terminal (or with `--json`) they
are refused with exit 3 unless `--yes` is given. Changes to a down link, or an
NM policy change without `--reconnect`, need no confirmation.

### Randomization modes (`--mode`)

| Mode | Behavior |
| ---- | -------- |
| `random` (default) | Unicast + locally administered (U/L bit set) |
| `local` | Same as `random` (explicit LAA) |
| `vendor` | Keep the device's own OUI, randomize the rest (globally administered; can coincide with another device's address — prefer `random`) |

### NetworkManager policies

| policy | effect on next activation |
|---|---|
| `random` | new random address each time |
| `stable` | stable private address per connection (derived by NM from a host secret and the connection's stable-id) — suited to trusted networks |
| `preserve` | keep whatever address the device has |
| `permanent` | the hardware address |

Without `--reconnect` the active connection keeps its address until it is next
activated. With `--reconnect`, macrandom re-activates it, waits for it to come
back, and checks the device address matches the policy (`random`/`stable` →
locally administered and not the permanent address; `permanent` → equals it;
`preserve` → unverifiable). On failure it writes the previous value back and
re-activates again.

A runtime `randomize` on an NM-managed device warns that NM may replace the
address on the next activation; NM policies are the durable option there.

## How a change is made safe

1. Take an exclusive `flock` (`$XDG_STATE_HOME/macrandom/operation.lock`);
   another running operation → exit 8.
2. Build and (if disruptive) confirm the plan.
3. Write recovery records for **all** targets (atomic: random `O_EXCL` temp,
   fsync, rename, directory fsync; mode 0600 in a 0700 dir; symlinks
   refused). If this fails, nothing is changed.
4. Per interface: `down` → `address` → `up`, wait `verify_settle_ms`, read the
   address back. Driver errors **and** silent non-application are failures.
5. If NM had the device connected, wait up to `reconnect_timeout_secs` for it
   to reconnect, try one `nmcli connection up`, and treat a failure as a
   failed change.
6. On any failure (or Ctrl+C), restore every interface changed by this
   operation (newest first) and the NM values recorded before modification,
   then read them back. Exit 7 if that succeeded, 9 if not (record kept as
   `rollback_failed`; `status` reports `mac.recovery.pending`).

Ctrl+C outside the change loop exits immediately (130); inside it the current
step finishes and the rollback runs before exiting 130.

## Persistence & paths (XDG)

| Path | Purpose |
| ---- | ------- |
| `~/.config/macrandom/config.json` | Optional settings |
| `~/.config/macrandom/profiles.json` | Profiles (`schema_version` 1, 0600) |
| `~/.local/state/macrandom/recovery.json` | Originals and NM originals (`schema_version` 2, 0600) |
| `~/.local/state/macrandom/history.json` | History (`schema_version` 1, 0600) |
| `~/.local/state/macrandom/operation.lock` | Operation lock |
| `~/.local/share/macrandom/original_macs.json` | 0.1.x originals — read and migrated, never modified |

Recovery records are keyed by the permanent MAC (iproute2 `permaddr`, sysfs
`addr_assign_type`, or `ethtool -P`), else the bus position (`pci:0000:03:00.0`),
else the name. A device that reappears under another name is matched; a
*different* device reusing a name is not (restore refuses with exit 5). The
first original wins: repeated randomization never overwrites it.

### Config keys (`config.json`)

```json
{
  "schema_version": 1,
  "mode": "fully_random",
  "persistent_nm": false,
  "extra_skip": ["mycustom0"],
  "privilege_helper": [],
  "command_timeout_secs": 15,
  "verify_settle_ms": 1000,
  "reconnect_timeout_secs": 30,
  "history_max_entries": 200,
  "history_max_age_days": 90,
  "history_record_macs": false
}
```

Unknown keys are rejected. `reconnect_timeout_secs: 0` disables the reconnect
check; `history_max_entries: 0` disables history.

## JSON output

See [docs/json.md](docs/json.md) for every document (`list`, `status`
report v1, plans, results, policies, profiles, history, errors).
`status --json` is a `privsec.report/v1` envelope that keeps the old
`backend` and `saved_originals` keys; saved MACs appear only with
`--show-macs`.

## Exit codes

| Code | Meaning |
| ---- | ------- |
| 0 | Success |
| 1 | Generic error |
| 2 | Interface not found, usage error, or required program missing |
| 3 | Refused: skipped by default (use `--force`) or disruptive change not confirmed (`--yes`) |
| 4 | Permission denied (CAP_NET_ADMIN for `ip`, polkit for `nmcli`) |
| 5 | No saved original to restore (or a different device uses the name) |
| 6 | Invalid input, config or state file |
| 7 | Command/I/O failure or change not applied (driver rejection, read-back mismatch, reconnect failure); prior state restored and verified |
| 8 | Another macrandom operation holds the lock |
| 9 | Rollback/restore could not be verified — recovery needed (see `status`) |
| 130 | Interrupted (Ctrl+C) |

## Limitations (read this)

1. **Not anonymity.** See the table above.
2. **Drivers differ.** Some NICs ignore or reset MAC changes; macrandom
   detects this by read-back and reports a failure, it cannot force it.
   Permanent address discovery may be unavailable; identity then falls back
   to bus position or name, and `status` marks such findings `unverified`.
3. **systemd-networkd** is detected but persistent configuration is not
   written; see [docs/systemd-networkd.md](docs/systemd-networkd.md).
4. **NetworkManager defaults** from `NetworkManager.conf` are not read; a
   connection with an unset policy is reported as `default` / `unverified`.
5. **Reconnect** is checked only for devices NM had connected before the
   change; other managers (iwd standalone, connman, netctl) are not observed.
6. Runtime changes are not persistent across reboot or re-plug; use NM policies.
7. **Legal / ToS.** Only use this on networks you are authorised to use.

## Development

All tests run without privileges against fake `ip`, `nmcli`, `ethtool` and
`systemctl` scripts (`tests/fakes/`) with temporary XDG directories, plus an
in-memory fake for engine unit tests. They never touch real interfaces.

```bash
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release --locked
```

## License

MIT © r3dg0d — see [LICENSE](LICENSE).

## See also

- [SECURITY.md](SECURITY.md) — vulnerability reporting
- [CONTRIBUTING.md](CONTRIBUTING.md) — development norms
- [CHANGELOG.md](CHANGELOG.md) — release history
