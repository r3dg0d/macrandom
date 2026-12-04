//! Interface inventory built from `ip -j -d link show`, with stable identity.

use crate::classify::{classify, InterfaceKind};
use crate::error::{MacrandomError, Result};
use crate::mac::MacAddress;
use crate::skip::{should_skip, skip_reason};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::str::FromStr;

const SYS_NET: &str = "/sys/class/net";

/// Raw link data from iproute2 JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Link {
    pub name: String,
    pub ifindex: u32,
    pub address: Option<MacAddress>,
    /// `permaddr` (only reported by iproute2 when it differs from `address`).
    pub permaddr: Option<MacAddress>,
    pub operstate: Option<String>,
    pub admin_up: bool,
    pub link_type: Option<String>,
    pub info_kind: Option<String>,
    pub parentbus: Option<String>,
    pub parentdev: Option<String>,
}

#[derive(Deserialize)]
struct IpLinkJson {
    #[serde(default)]
    ifindex: u32,
    ifname: String,
    #[serde(default)]
    flags: Vec<String>,
    operstate: Option<String>,
    link_type: Option<String>,
    address: Option<String>,
    permaddr: Option<String>,
    parentbus: Option<String>,
    parentdev: Option<String>,
    linkinfo: Option<IpLinkInfo>,
}

#[derive(Deserialize)]
struct IpLinkInfo {
    info_kind: Option<String>,
}

/// Parse `ip -j -d link show` output.
pub fn parse_ip_links(json: &str) -> Result<Vec<Link>> {
    let raw: Vec<IpLinkJson> = serde_json::from_str(json.trim().trim_start_matches('\u{feff}'))
        .map_err(|e| MacrandomError::Other(format!("unexpected `ip -j link` output: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|r| {
            let mac = |s: Option<String>| s.and_then(|v| MacAddress::from_str(&v).ok());
            Link {
                name: r.ifname,
                ifindex: r.ifindex,
                address: mac(r.address),
                permaddr: mac(r.permaddr),
                operstate: r.operstate,
                admin_up: r.flags.iter().any(|f| f == "UP"),
                link_type: r.link_type,
                info_kind: r.linkinfo.and_then(|l| l.info_kind),
                parentbus: r.parentbus,
                parentdev: r.parentdev,
            }
        })
        .collect())
}

/// Where the permanent (hardware) address came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentSource {
    /// iproute2 `permaddr` (kernel IFLA_PERM_ADDRESS, differs from current).
    IpPermaddr,
    /// `ethtool -P`.
    Ethtool,
    /// sysfs `addr_assign_type` is 0 (NET_ADDR_PERM): the current address is
    /// the permanent one.
    SysfsAssignType,
    /// Imported from a pre-0.2.0 record; not re-verified.
    Legacy,
    Unknown,
}

/// Stable identity of a device that survives renames and re-plugging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub permanent_mac: Option<MacAddress>,
    pub permanent_source: PermanentSource,
    /// e.g. `pci:0000:03:00.0` from iproute2 parentbus/parentdev.
    pub bus_id: Option<String>,
}

impl Identity {
    /// Record key. Prefers the permanent MAC, then the bus position, then the
    /// interface name (weakest: does not survive renames).
    pub fn key(&self, name: &str) -> String {
        if let Some(p) = self.permanent_mac {
            format!("perm:{p}")
        } else if let Some(b) = &self.bus_id {
            format!("bus:{b}")
        } else {
            format!("name:{name}")
        }
    }
}

/// Snapshot of a network interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub kind: InterfaceKind,
    pub current_mac: Option<MacAddress>,
    pub permanent_mac: Option<MacAddress>,
    pub identity: Identity,
    pub operstate: Option<String>,
    pub is_up: bool,
    pub skipped_by_default: bool,
    pub skip_reason: Option<String>,
}

impl Interface {
    /// Build from a link; `ethtool_perm` is consulted only when iproute2 did
    /// not report `permaddr`.
    pub fn from_link(link: &Link, ethtool_perm: impl FnOnce(&str) -> Option<MacAddress>) -> Self {
        let sys = PathBuf::from(SYS_NET).join(&link.name);
        let sys_hint: Option<&Path> = sys.exists().then_some(sys.as_path());
        let mut kind = classify(&link.name, sys_hint);
        if kind == InterfaceKind::Unknown || kind == InterfaceKind::Ethernet {
            kind = match link.info_kind.as_deref() {
                Some("bridge") => InterfaceKind::Bridge,
                Some("bond") => InterfaceKind::Bond,
                Some("vlan") => InterfaceKind::Vlan,
                Some("wireguard") => InterfaceKind::WireGuard,
                Some("tun") => InterfaceKind::Vpn,
                Some("veth") => InterfaceKind::Container,
                Some("macvlan" | "macvtap" | "dummy" | "ipvlan") => InterfaceKind::Virtual,
                _ => kind,
            };
        }
        if link.link_type.as_deref() == Some("loopback") {
            kind = InterfaceKind::Loopback;
        }
        let assign_type = sys_hint
            .and_then(|p| std::fs::read_to_string(p.join("addr_assign_type")).ok())
            .map(|s| s.trim().to_string());
        let (permanent_mac, permanent_source) = match link.permaddr {
            Some(p) => (Some(p), PermanentSource::IpPermaddr),
            None if assign_type.as_deref() == Some("0") && link.address.is_some() => {
                (link.address, PermanentSource::SysfsAssignType)
            }
            None => match ethtool_perm(&link.name) {
                Some(p) => (Some(p), PermanentSource::Ethtool),
                None => (None, PermanentSource::Unknown),
            },
        };
        let bus_id = match (&link.parentbus, &link.parentdev) {
            (Some(b), Some(d)) => Some(format!("{b}:{d}")),
            _ => None,
        };
        let skipped = should_skip(&link.name, kind);
        Self {
            name: link.name.clone(),
            kind,
            current_mac: link.address,
            permanent_mac,
            identity: Identity {
                permanent_mac,
                permanent_source,
                bus_id,
            },
            operstate: link.operstate.clone(),
            is_up: link.admin_up,
            skipped_by_default: skipped,
            skip_reason: skip_reason(&link.name, kind).map(str::to_string),
        }
    }

    /// Merge config `extra_skip` prefixes into the skip decision.
    pub fn with_extra_skip(mut self, extra: &[String]) -> Self {
        use crate::skip::should_skip_with_extra;
        if !self.skipped_by_default && should_skip_with_extra(&self.name, self.kind, extra) {
            self.skipped_by_default = true;
            self.skip_reason = Some("matches config extra_skip".into());
        }
        self
    }

    pub fn key(&self) -> String {
        self.identity.key(&self.name)
    }
}

/// Parse `ethtool -P` output.
pub fn parse_ethtool_permanent(out: &str) -> Option<MacAddress> {
    out.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Permanent address:")?;
        let mac = MacAddress::from_str(rest.trim()).ok()?;
        (mac.as_bytes() != &[0; 6]).then_some(mac)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[
 {"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP","LOWER_UP"],"operstate":"UNKNOWN","link_type":"loopback","address":"00:00:00:00:00:00"},
 {"ifindex":3,"ifname":"wlfake0","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"operstate":"UP","link_type":"ether","address":"02:00:00:aa:bb:cc","permaddr":"02:00:00:00:00:01","parentbus":"pci","parentdev":"0000:03:00.0"},
 {"ifindex":4,"ifname":"brfake","flags":["BROADCAST"],"operstate":"DOWN","link_type":"ether","address":"02:00:00:00:00:09","linkinfo":{"info_kind":"bridge"}}
]"#;

    #[test]
    fn parses_ip_json_and_identity() {
        let links = parse_ip_links(SAMPLE).unwrap();
        assert_eq!(links.len(), 3);
        let w = Interface::from_link(&links[1], |_| panic!("permaddr present"));
        assert_eq!(w.kind, InterfaceKind::Wifi);
        assert!(w.is_up);
        assert_eq!(w.identity.permanent_source, PermanentSource::IpPermaddr);
        assert_eq!(w.key(), "perm:02:00:00:00:00:01");
        let lo = Interface::from_link(&links[0], |_| None);
        assert_eq!(lo.kind, InterfaceKind::Loopback);
        assert!(lo.skipped_by_default);
        let br = Interface::from_link(&links[2], |_| None);
        assert_eq!(br.kind, InterfaceKind::Bridge);
        assert_eq!(br.key(), "name:brfake");
    }

    #[test]
    fn ethtool_fallback_and_zero() {
        assert_eq!(
            parse_ethtool_permanent("Permanent address: 02:00:00:00:00:05\n")
                .unwrap()
                .to_string(),
            "02:00:00:00:00:05"
        );
        assert!(parse_ethtool_permanent("Permanent address: 00:00:00:00:00:00").is_none());
        let links = parse_ip_links(SAMPLE).unwrap();
        let mut l = links[1].clone();
        l.permaddr = None;
        l.parentbus = None;
        let i = Interface::from_link(&l, |_| None);
        assert_eq!(i.identity.permanent_source, PermanentSource::Unknown);
        assert_eq!(i.key(), "name:wlfake0");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_ip_links("not json").is_err());
    }
}
