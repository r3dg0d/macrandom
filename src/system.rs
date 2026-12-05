//! The boundary between macrandom's logic and the live system.
//!
//! [`NetOps`] is implemented by [`RealSystem`] (iproute2, nmcli, ethtool,
//! systemctl through the bounded runner) and by in-memory fakes in tests.

use crate::error::{MacrandomError, Result};
use crate::exec::{self, argv};
use crate::iface::{parse_ethtool_permanent, parse_ip_links, Link};
use crate::mac::MacAddress;
use crate::nm::{parse_connection_list, parse_device_status, NmConnection, NmDevice};
use std::time::Duration;
use tracing::debug;

pub trait NetOps {
    fn links(&self) -> Result<Vec<Link>>;
    fn link(&self, name: &str) -> Result<Option<Link>> {
        Ok(self.links()?.into_iter().find(|l| l.name == name))
    }
    fn ethtool_permanent(&self, name: &str) -> Option<MacAddress>;
    fn set_down(&self, name: &str) -> Result<()>;
    fn set_up(&self, name: &str) -> Result<()>;
    fn set_address(&self, name: &str, mac: &MacAddress) -> Result<()>;

    fn nm_running(&self) -> bool;
    fn networkd_running(&self) -> bool;
    fn nm_devices(&self) -> Result<Vec<NmDevice>>;
    /// Resolve a connection by UUID or name.
    fn nm_connection(&self, uuid_or_id: &str) -> Result<NmConnection>;
    /// Set (or with `""` reset) a connection's cloned-mac-address property.
    fn nm_set_cloned(&self, uuid: &str, setting_key: &str, value: &str) -> Result<()>;
    /// Activate a connection (disruptive).
    fn nm_up(&self, uuid: &str) -> Result<()>;

    /// Wait before verifying (no-op in fakes).
    fn settle(&self, ms: u64);

    /// The argv that would run for a privileged link change (for previews).
    fn privileged_argv(&self, args: &[&str]) -> Vec<String>;
}

/// Live implementation.
pub struct RealSystem {
    pub timeout: Duration,
    pub privilege_helper: Vec<String>,
}

impl RealSystem {
    pub fn new(timeout_secs: u64, privilege_helper: Vec<String>) -> Self {
        Self {
            timeout: Duration::from_secs(timeout_secs),
            privilege_helper,
        }
    }

    fn run_checked(&self, argv: &[String], timeout: Duration) -> Result<String> {
        debug!("running: {}", exec::display_argv(argv));
        let out = exec::run(argv, timeout)?;
        if out.success() {
            return Ok(out.stdout);
        }
        let stderr = out.stderr.trim().to_string();
        let lower = stderr.to_lowercase();
        if lower.contains("not permitted")
            || lower.contains("permission denied")
            || lower.contains("not authorized")
            || lower.contains("insufficient privileges")
        {
            return Err(MacrandomError::PermissionDenied(exec::display_argv(argv)));
        }
        Err(MacrandomError::CommandExit {
            cmd: exec::display_argv(argv),
            status: out.code.unwrap_or(-1),
            stderr,
        })
    }

    fn ip_set(&self, args: &[&str]) -> Result<()> {
        let argv = self.privileged_argv(args);
        self.run_checked(&argv, self.timeout).map(|_| ())
    }

    fn nmcli(&self, args: &[&str]) -> Result<String> {
        let mut v = vec!["nmcli".to_string()];
        v.extend(args.iter().map(|s| s.to_string()));
        self.run_checked(&v, self.timeout)
    }
}

impl NetOps for RealSystem {
    fn links(&self) -> Result<Vec<Link>> {
        let out = self.run_checked(&argv(&["ip", "-j", "-d", "link", "show"]), self.timeout)?;
        parse_ip_links(&out)
    }

    fn link(&self, name: &str) -> Result<Option<Link>> {
        let out = exec::run(
            &argv(&["ip", "-j", "-d", "link", "show", "dev", name]),
            self.timeout,
        )?;
        if !out.success() {
            if out.stderr.contains("does not exist") {
                return Ok(None);
            }
            return Err(MacrandomError::CommandExit {
                cmd: format!("ip -j -d link show dev {name}"),
                status: out.code.unwrap_or(-1),
                stderr: out.stderr.trim().to_string(),
            });
        }
        Ok(parse_ip_links(&out.stdout)?.into_iter().next())
    }

    fn ethtool_permanent(&self, name: &str) -> Option<MacAddress> {
        let out = exec::run(&argv(&["ethtool", "-P", name]), self.timeout).ok()?;
        out.success()
            .then(|| parse_ethtool_permanent(&out.stdout))
            .flatten()
    }

    fn set_down(&self, name: &str) -> Result<()> {
        self.ip_set(&["link", "set", "dev", name, "down"])
    }

    fn set_up(&self, name: &str) -> Result<()> {
        self.ip_set(&["link", "set", "dev", name, "up"])
    }

    fn set_address(&self, name: &str, mac: &MacAddress) -> Result<()> {
        let m = mac.to_string_canonical();
        self.ip_set(&["link", "set", "dev", name, "address", &m])
    }

    fn nm_running(&self) -> bool {
        matches!(self.nmcli(&["-t", "-f", "RUNNING", "general"]),
            Ok(s) if s.trim().eq_ignore_ascii_case("running"))
    }

    fn networkd_running(&self) -> bool {
        exec::run(
            &argv(&[
                "systemctl",
                "--no-ask-password",
                "is-active",
                "--quiet",
                "systemd-networkd",
            ]),
            self.timeout,
        )
        .map(|o| o.success())
        .unwrap_or(false)
    }

    fn nm_devices(&self) -> Result<Vec<NmDevice>> {
        let out = self.nmcli(&[
            "-t",
            "-f",
            "DEVICE,TYPE,STATE,CON-UUID,CONNECTION",
            "device",
            "status",
        ])?;
        Ok(parse_device_status(&out))
    }

    fn nm_connection(&self, uuid_or_id: &str) -> Result<NmConnection> {
        let list = self.nmcli(&["-t", "-f", "NAME,UUID,TYPE", "connection", "show"])?;
        let rows = parse_connection_list(&list);
        let (id, uuid, conn_type) = rows
            .iter()
            .find(|(_, u, _)| u == uuid_or_id)
            .or_else(|| {
                let by_name: Vec<_> = rows.iter().filter(|(n, _, _)| n == uuid_or_id).collect();
                (by_name.len() == 1).then(|| by_name[0])
            })
            .cloned()
            .ok_or_else(|| {
                MacrandomError::Config(format!(
                    "NetworkManager connection '{uuid_or_id}' not found (or the name is ambiguous; use the UUID)"
                ))
            })?;
        let cloned_mac = match crate::nm::setting_key_for_type(&conn_type) {
            Some(key) => self
                .nmcli(&["-g", key, "connection", "show", &uuid])?
                .trim()
                .replace("\\:", ":"),
            None => String::new(),
        };
        Ok(NmConnection {
            uuid,
            id,
            conn_type,
            cloned_mac,
        })
    }

    fn nm_set_cloned(&self, uuid: &str, setting_key: &str, value: &str) -> Result<()> {
        self.nmcli(&["connection", "modify", uuid, setting_key, value])
            .map(|_| ())
    }

    fn nm_up(&self, uuid: &str) -> Result<()> {
        let wait = self.timeout.as_secs().max(5).to_string();
        let v = argv(&["nmcli", "--wait", &wait, "connection", "up", uuid]);
        self.run_checked(&v, self.timeout + Duration::from_secs(10))
            .map(|_| ())
    }

    fn settle(&self, ms: u64) {
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    fn privileged_argv(&self, args: &[&str]) -> Vec<String> {
        let mut v = self.privilege_helper.clone();
        v.push("ip".into());
        v.extend(args.iter().map(|s| s.to_string()));
        v
    }
}
