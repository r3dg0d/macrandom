# macrandom JSON interface (for widgets and scripts)

All commands below are non-interactive. JSON goes to stdout as one complete
document; logs go to stderr. Every document has either `schema`
(`privsec.report/v1`) or an integer `schema_version` (currently `2`, profiles
`1`). Fields may be added; existing fields keep their meaning within a schema
version.

On any error under `--json`, if no other document was printed, stdout carries:

```json
{ "schema_version": 2, "kind": "error",
  "error": { "code": "no_saved_original", "exit_code": 5, "message": "..." } }
```

`code` values: `interface_not_found`, `skipped_by_default`, `permission_denied`,
`dependency_missing`, `command_failed`, `command_exit`, `timeout`,
`invalid_mac`, `no_saved_original`, `io`, `json`, `config`, `state`,
`lock_conflict`, `not_confirmed`, `not_applied`, `recovery_needed`,
`interrupted`, `other`. Exit codes are listed in the README.

## Read-only commands (safe to poll)

| command | document |
|---|---|
| `macrandom --json list [--all]` | interface inventory (main widget source) |
| `macrandom --json status [--show-macs]` | `privsec.report/v1` report |
| `macrandom --json policy show [--connection C]` | NetworkManager MAC policies |
| `macrandom --json profile list` | user profiles |
| `macrandom --json history [--limit N]` | operation history |
| `macrandom --json --dry-run <mutating command>` / `preview` | plan (impact preview) |

Each call runs a handful of bounded subprocesses (`ip -j -d link show`,
`nmcli -t ...`, optionally `ethtool -P`); poll at most every few seconds.

### `list` — `kind: "interfaces"`

```json
{
  "schema_version": 2,
  "kind": "interfaces",
  "backend": "network_manager",          // network_manager | systemd_networkd | both | neither
  "network_manager": true,
  "interfaces": [
    {
      "name": "wlan0",
      "kind": "wifi",                     // ethernet wifi loopback bridge bond vlan tunnel wireguard vpn container virtual unknown
      "current_mac": "02:00:00:00:10:01",
      "permanent_mac": "02:00:00:00:10:01", // null when unknown
      "permanent_mac_source": "ethtool",  // ip_permaddr | sysfs_assign_type | ethtool | legacy | unknown
      "operstate": "UP",
      "is_up": true,
      "connection_status": "connected",   // NM device state when NM manages it, else operstate (lowercase)
      "skipped_by_default": false,
      "skip_reason": null,
      "locally_administered": false,
      "differs_from_permanent": false,     // null when permanent unknown
      "original_mac_saved": true,          // original MAC availability
      "original_mac": "02:00:00:00:10:01", // null when not saved
      "recovery_status": "applied",        // none | saved | applying | applied | rolled_back | rollback_failed | restoring | restored | restore_failed
      "recovery": {                        // null when no record
        "phase": "applied", "saved_at": "...", "updated_at": "...",
        "needs_attention": false, "applied_mac": "02:..."
      },
      "nm": {                              // null when NM is not running or does not know the device
        "managed": true, "state": "connected", "device_type": "wifi",
        "connection_uuid": "…", "connection_id": "…",
        "policy": "default"                 // randomization policy: cloned-mac-address of the active connection ("default" = unset); null if none
      }
    }
  ]
}
```

`needs_attention: true` (phases `applying`, `rollback_failed`, `restoring`,
`restore_failed`) means an operation was interrupted or could not be
verified: offer `macrandom restore <name>`.

### `status` — `privsec.report/v1`

Envelope per `privsec-tools/docs/schema/privsec-report-v1.md` plus additive
top-level keys kept for opsec-check and older consumers:

| key | meaning |
|---|---|
| `backend` | as in `list` (string) |
| `network_manager`, `systemd_networkd` | booleans |
| `paths` | `config_dir`, `cache_dir`, `data_dir`, `state_dir`, `config_file` |
| `saved_originals[]` | `interface`, `saved_at`, `phase`, `needs_attention`, `identity` (`permanent_mac`/`bus`/`name`), `device_present` (null if inventory failed); `original_mac` and `last_randomized_to` only with `--show-macs` |
| `nm_settings_saved` | number of NM connection originals recorded |
| `migrated_from` | path of a 0.1.x file imported in memory, if any |
| `macs_redacted` | true unless `--show-macs` |

Finding ids: `mac.backend`, `mac.networkd.persistence`, `mac.recovery.clean`,
`mac.recovery.pending`, `mac.recovery.unreadable`, `mac.inventory.unavailable`,
`mac.iface.<name>.address`, `mac.nm.<name>.policy`. A connection using NM's
default policy is `unverified` (the global default in NetworkManager.conf is
not read); an unknown permanent address is `unverified`, never a pass.

### `policy show` — `kind: "policies"`

```json
{ "schema_version": 2, "kind": "policies", "network_manager": true,
  "connections": [ { "connection_uuid": "…", "connection_id": "…",
    "connection_type": "802-11-wireless", "device": "wlan0", "active": true,
    "policy": "stable", "managed_by_macrandom": true,
    "original_value_saved": "" } ] }
```

`original_value_saved` is the value `policy restore` will write back (`""` =
unset/NM default); null when macrandom never changed the connection.

### `profile list` — `kind: "profiles"`

```json
{ "schema_version": 1, "kind": "profiles", "profiles": [
  { "name": "home", "connection": "<uuid>", "trusted": true,
    "action": { "kind": "nm_policy", "policy": "stable" } },
  { "name": "lab", "interface": "eth0", "trusted": false,
    "action": { "kind": "runtime", "mode": "locally_administered" } } ] }
```

### `history`

```json
{ "schema_version": 1, "entries": [ { "operation_id": "…", "at": "…",
  "operation": "randomize", "outcome": "succeeded",
  "items": [ { "interface": "eth0", "connection": null, "result": "applied" } ],
  "message": null } ] }
```

`operation`: `randomize`, `restore`, `restore_permanent`, `policy_set`,
`policy_restore`. Items carry `from`/`to` only when `history_record_macs` is
enabled.

## Preview — `kind: "plan"`

`--dry-run` (or `preview`) on `randomize`, `vendor`, `restore`, `policy set`,
`policy restore`, `profile apply`:

```json
{
  "schema_version": 2, "kind": "plan", "operation": "randomize",
  "dry_run": true, "outcome": "preview",         // "not_confirmed" when refused without --yes
  "disruptive": true,                            // needs confirmation (--yes)
  "steps": [ { "interface": "eth0", "from_mac": "…", "to_mac": "…",
               "was_up": true, "commands": ["ip link set dev eth0 down", "…"] } ],
  "nm_changes": [ { "connection_uuid": "…", "connection_id": "…",
                    "setting": "802-11-wireless.cloned-mac-address",
                    "from": "", "to": "stable", "command": "nmcli connection modify …" } ],
  "impact": [ { "interface": "eth0", "connection_uuid": "…", "connection_id": "…",
                "will_drop": true, "reason": "…" } ],
  "privileged_commands": ["ip link set dev eth0 down", "…"],  // need CAP_NET_ADMIN
  "polkit_commands": ["nmcli connection modify …"],           // authorised by NM/polkit
  "warnings": ["…"]
}
```

For random modes `to_mac` is a sample; a fresh address is generated when the
change is applied. A widget should show the plan, ask the user (PsConfirm),
then run the same command with `--yes`.

## Results — `kind: "result"`

`randomize`, `vendor`, `restore`, `profile apply` (runtime):

```json
{ "schema_version": 2, "kind": "result", "operation": "randomize",
  "operation_id": "…", "outcome": "succeeded",   // succeeded | failed_rolled_back | recovery_needed
  "dry_run": false, "error": null,
  "results": [ { "interface": "eth0", "old_mac": "…", "new_mac": "…",
     "mode": "fully-random", "persistent_nm": false, "dry_run": false,
     "status": "applied",          // applied | rolled_back | rollback_failed | restored | restore_failed | not_attempted
     "read_back_mac": "…", "verified": true,
     "reconnected": true,           // null when not applicable
     "errors": [] } ] }
```

`policy set` / `policy restore` / `profile apply` (NM):

```json
{ "schema_version": 2, "kind": "result", "operation": "policy_set",
  "operation_id": "…", "outcome": "succeeded",
  "connection_uuid": "…", "connection_id": "…",
  "setting": "802-11-wireless.cloned-mac-address",
  "previous_value": "", "requested_value": "stable", "read_back_value": "stable",
  "reconnected": null,
  "device_address_check": "not_checked",   // verified | mismatch | unverifiable | not_checked
  "errors": [] }
```

A result is printed even when the operation failed; the exit code says how
(7 = failed and rolled back, 9 = recovery needed, 4 = permission denied).
