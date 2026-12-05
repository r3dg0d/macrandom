# systemd-networkd and MAC persistence — findings

macrandom detects systemd-networkd (`systemctl is-active systemd-networkd`)
and its runtime path (`ip link set … address …`) works on networkd-managed
links. It does **not** write networkd or udev configuration. This note records
why and what to do instead.

## How networkd/udev choose a MAC

- The address is set when the link appears, by `systemd-udevd` applying the
  first matching `.link` file (`/etc/systemd/network/*.link`, falling back to
  `/usr/lib/systemd/network/99-default.link`).
- `[Link] MACAddressPolicy=` accepts `persistent` (stable per machine and
  interface name, derived from `/etc/machine-id`), `random` (new on every
  appearance), and `none` (keep the hardware address). `MACAddress=` sets an
  explicit address.
- `.network` files can also set `[Link] MACAddress=` while networkd configures
  the link.
- Changes to `.link` files only apply when the device is (re)added: reboot,
  re-plug, or `udevadm trigger --action=add /sys/class/net/<if>` — which
  briefly removes the link.

## Why macrandom does not implement it

- Writing under `/etc/systemd/network/` needs root for the whole file write,
  not a narrow capability; a mistaken match (e.g. matching by `OriginalName=`
  on a renamed device) can change or break the wrong interface at next boot.
- Effects are deferred to the next udev "add" event, so macrandom could not
  verify the result by reading it back, which its rules require.
- Rolling back requires the original file contents and another udev event.

Given those, an automated implementation could not meet the "verify and roll
back" guarantees, so it is left to the administrator.

## Manual equivalent (administrator, root)

```ini
# /etc/systemd/network/10-wlan-random.link
[Match]
PermanentMACAddress=02:00:00:00:10:01   # your device's permanent address

[Link]
MACAddressPolicy=random                  # or: persistent
```

Then re-plug or reboot, and check with `macrandom list` (the
`differs_from_permanent` and `locally_administered` fields). macrandom's
`status` reports `mac.networkd.persistence` as an informational finding when
networkd is active.
