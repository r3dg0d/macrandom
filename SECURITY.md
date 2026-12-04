# Security Policy

## Supported versions

| Version | Supported |
| ------- | --------- |
| 0.2.x   | Yes       |
| 0.1.x   | No        |

## Reporting a vulnerability

Please open a **private** security advisory on GitHub:

https://github.com/r3dg0d/macrandom/security/advisories/new

Or email the maintainer via the address on the GitHub profile **r3dg0d**.

Do **not** file public issues for vulnerabilities that could let an unprivileged
user change another user's interface state or escalate privileges.

## Scope notes

- Runtime MAC changes need `CAP_NET_ADMIN` for `ip link set` only; NM policy
  changes go through polkit. Running the whole tool as root is not required
  (see README "Privileges" and the `privilege_helper` config key).
- Original MACs are stored in `~/.local/state/macrandom/recovery.json` (0600,
  dir 0700, atomic writes, symlinks refused). History omits MACs by default.
- macrandom only sets random/locally-administered addresses, the device's
  own permanent/original address, or (opt-in `vendor` mode) its own OUI. It
  does not copy other devices' addresses and is not meant for bypassing
  network access controls.
- This project does **not** provide anonymity. See the README limitations.

## Hardening expectations

- No network listeners
- No phone-home
- Prefer `ip` + optional `nmcli`/`ethtool`; bounded subprocesses with argv only
