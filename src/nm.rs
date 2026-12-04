//! NetworkManager data types and `nmcli` output parsing.
//!
//! The commands themselves run through [`crate::system::RealSystem`]; this
//! module only knows the formats.

use crate::error::{MacrandomError, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkBackend {
    NetworkManager,
    SystemdNetworkd,
    Neither,
    Both,
}

impl NetworkBackend {
    pub fn from_flags(nm: bool, networkd: bool) -> Self {
        match (nm, networkd) {
            (true, true) => Self::Both,
            (true, false) => Self::NetworkManager,
            (false, true) => Self::SystemdNetworkd,
            (false, false) => Self::Neither,
        }
    }
}

/// NetworkManager `*.cloned-mac-address` keyword policies macrandom manages.
/// Explicit addresses are deliberately not offered here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MacPolicy {
    /// New random address on every activation.
    Random,
    /// Stable per-connection address derived from a host secret and the
    /// connection's stable-id (a "stable private address").
    Stable,
    /// Keep whatever address the device has at activation.
    Preserve,
    /// Use the permanent hardware address.
    Permanent,
}

impl MacPolicy {
    pub fn as_nm(&self) -> &'static str {
        match self {
            Self::Random => "random",
            Self::Stable => "stable",
            Self::Preserve => "preserve",
            Self::Permanent => "permanent",
        }
    }
}

impl fmt::Display for MacPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_nm())
    }
}

impl FromStr for MacPolicy {
    type Err = MacrandomError;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "random" => Ok(Self::Random),
            "stable" => Ok(Self::Stable),
            "preserve" => Ok(Self::Preserve),
            "permanent" => Ok(Self::Permanent),
            other => Err(MacrandomError::Config(format!(
                "unknown policy '{other}' (expected random, stable, preserve, permanent)"
            ))),
        }
    }
}

/// One row of `nmcli -t -f DEVICE,TYPE,STATE,CON-UUID,CONNECTION device status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NmDevice {
    pub device: String,
    pub device_type: String,
    pub state: String,
    pub connection_uuid: Option<String>,
    pub connection_id: Option<String>,
}

impl NmDevice {
    pub fn managed(&self) -> bool {
        !self.state.starts_with("unmanaged")
    }
    pub fn connected(&self) -> bool {
        self.state == "connected"
    }
}

/// A connection profile's MAC-relevant settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NmConnection {
    pub uuid: String,
    pub id: String,
    /// `802-11-wireless` or `802-3-ethernet` (others are unsupported).
    pub conn_type: String,
    /// Raw `cloned-mac-address` value; empty means "unset / NM default".
    pub cloned_mac: String,
}

impl NmConnection {
    pub fn setting_key(&self) -> Option<&'static str> {
        setting_key_for_type(&self.conn_type)
    }
}

pub fn setting_key_for_type(conn_type: &str) -> Option<&'static str> {
    match conn_type {
        "802-11-wireless" | "wifi" => Some("802-11-wireless.cloned-mac-address"),
        "802-3-ethernet" | "ethernet" => Some("802-3-ethernet.cloned-mac-address"),
        _ => None,
    }
}

/// Split one line of nmcli terse output, honouring `\:` and `\\` escapes.
pub fn split_terse(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    fields.last_mut().unwrap().push(n);
                }
            }
            ':' => fields.push(String::new()),
            _ => fields.last_mut().unwrap().push(c),
        }
    }
    fields
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && t != "--").then(|| t.to_string())
}

pub fn parse_device_status(out: &str) -> Vec<NmDevice> {
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| {
            let f = split_terse(l);
            if f.len() < 5 {
                return None;
            }
            Some(NmDevice {
                device: f[0].clone(),
                device_type: f[1].clone(),
                state: f[2].clone(),
                connection_uuid: non_empty(&f[3]),
                connection_id: non_empty(&f[4..].join(":")),
            })
        })
        .collect()
}

/// Parse `nmcli -t -f NAME,UUID,TYPE connection show`.
pub fn parse_connection_list(out: &str) -> Vec<(String, String, String)> {
    out.lines()
        .filter_map(|l| {
            let f = split_terse(l);
            (f.len() >= 3).then(|| (f[0].clone(), f[1].clone(), f[2].clone()))
        })
        .collect()
}

/// Expected effect of a policy on the device address, for verification.
pub fn policy_expectation(policy: &str) -> PolicyExpectation {
    match policy {
        "permanent" => PolicyExpectation::EqualsPermanent,
        "random" | "stable" | "stable-ssid" => PolicyExpectation::LocallyAdministered,
        _ => PolicyExpectation::Unverifiable,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyExpectation {
    EqualsPermanent,
    LocallyAdministered,
    Unverifiable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terse_escapes() {
        assert_eq!(split_terse(r"a\:b:c\\d:"), vec!["a:b", r"c\d", ""]);
    }

    #[test]
    fn device_status_rows() {
        let out = "wlfake0:wifi:connected:11111111-2222-3333-4444-555555555555:Example\\: Net\n\
                   enfake0:ethernet:unavailable::\nlo:loopback:unmanaged::\n";
        let d = parse_device_status(out);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].connection_id.as_deref(), Some("Example: Net"));
        assert!(d[0].connected());
        assert_eq!(d[1].connection_uuid, None);
        assert!(!d[2].managed());
    }

    #[test]
    fn policy_parse_and_keys() {
        assert_eq!("Stable".parse::<MacPolicy>().unwrap(), MacPolicy::Stable);
        assert!("02:00:00:00:00:01".parse::<MacPolicy>().is_err());
        assert_eq!(
            setting_key_for_type("802-11-wireless"),
            Some("802-11-wireless.cloned-mac-address")
        );
        assert_eq!(setting_key_for_type("vpn"), None);
    }
}
