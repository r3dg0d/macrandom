//! In-memory [`NetOps`] fake with failure injection (unit tests only).

use crate::error::{MacrandomError, Result};
use crate::iface::Link;
use crate::mac::MacAddress;
use crate::nm::{NmConnection, NmDevice};
use crate::system::NetOps;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct FakeState {
    pub links: Vec<Link>,
    pub nm: bool,
    pub devices: Vec<NmDevice>,
    pub conns: BTreeMap<String, NmConnection>,
    /// `ip link set address` fails with an error.
    pub reject: BTreeSet<String>,
    /// `ip link set address` succeeds but the address does not change.
    pub ignore: BTreeSet<String>,
    /// Fails after this many successful address changes overall.
    pub fail_restore_on: BTreeSet<String>,
    pub fail_up: BTreeSet<String>,
    /// Device does not come back after a change until `nm_up` is called.
    pub no_auto_reconnect: BTreeSet<String>,
    pub nm_up_fails: bool,
    pub nm_set_ignored: bool,
    pub calls: Vec<String>,
    pub address_sets: BTreeMap<String, usize>,
}

pub struct FakeNet(pub RefCell<FakeState>);

pub fn mac(n: u8) -> MacAddress {
    MacAddress::new([0x02, 0, 0, 0, 0, n])
}

impl FakeNet {
    pub fn new() -> Self {
        FakeNet(RefCell::new(FakeState::default()))
    }

    pub fn add_link(&self, name: &str, cur: u8, perm: Option<u8>, up: bool) {
        self.0.borrow_mut().links.push(Link {
            name: name.into(),
            ifindex: 1,
            address: Some(mac(cur)),
            permaddr: perm.map(mac),
            operstate: Some(if up { "UP" } else { "DOWN" }.into()),
            admin_up: up,
            link_type: Some("ether".into()),
            ..Default::default()
        });
    }

    pub fn add_nm(&self, dev: &str, uuid: &str, cloned: &str) {
        let mut s = self.0.borrow_mut();
        s.nm = true;
        s.devices.push(NmDevice {
            device: dev.into(),
            device_type: "wifi".into(),
            state: "connected".into(),
            connection_uuid: Some(uuid.into()),
            connection_id: Some("Example Net".into()),
        });
        s.conns.insert(
            uuid.into(),
            NmConnection {
                uuid: uuid.into(),
                id: "Example Net".into(),
                conn_type: "802-11-wireless".into(),
                cloned_mac: cloned.into(),
            },
        );
    }

    pub fn addr(&self, name: &str) -> MacAddress {
        self.0
            .borrow()
            .links
            .iter()
            .find(|l| l.name == name)
            .unwrap()
            .address
            .unwrap()
    }

    pub fn is_up(&self, name: &str) -> bool {
        self.0
            .borrow()
            .links
            .iter()
            .find(|l| l.name == name)
            .unwrap()
            .admin_up
    }

    fn set_dev_state(&self, name: &str, state: &str) {
        if let Some(d) = self
            .0
            .borrow_mut()
            .devices
            .iter_mut()
            .find(|d| d.device == name)
        {
            d.state = state.into();
        }
    }
}

impl NetOps for FakeNet {
    /// Like iproute2: `permaddr` only when it differs from the current address.
    fn links(&self) -> Result<Vec<Link>> {
        Ok(self
            .0
            .borrow()
            .links
            .iter()
            .cloned()
            .map(|mut l| {
                if l.permaddr == l.address {
                    l.permaddr = None;
                }
                l
            })
            .collect())
    }
    /// Like `ethtool -P`: always the stored permanent address.
    fn ethtool_permanent(&self, name: &str) -> Option<MacAddress> {
        self.0
            .borrow()
            .links
            .iter()
            .find(|l| l.name == name)
            .and_then(|l| l.permaddr)
    }
    fn set_down(&self, name: &str) -> Result<()> {
        let mut s = self.0.borrow_mut();
        s.calls.push(format!("down {name}"));
        if let Some(l) = s.links.iter_mut().find(|l| l.name == name) {
            l.admin_up = false;
        }
        drop(s);
        self.set_dev_state(name, "disconnected");
        Ok(())
    }
    fn set_up(&self, name: &str) -> Result<()> {
        let mut s = self.0.borrow_mut();
        s.calls.push(format!("up {name}"));
        if s.fail_up.contains(name) {
            return Err(MacrandomError::CommandExit {
                cmd: format!("ip link set dev {name} up"),
                status: 2,
                stderr: "RTNETLINK answers: Device or resource busy".into(),
            });
        }
        if let Some(l) = s.links.iter_mut().find(|l| l.name == name) {
            l.admin_up = true;
        }
        let auto = !s.no_auto_reconnect.contains(name);
        drop(s);
        if auto {
            self.set_dev_state(name, "connected");
        }
        Ok(())
    }
    fn set_address(&self, name: &str, m: &MacAddress) -> Result<()> {
        let mut s = self.0.borrow_mut();
        s.calls.push(format!("address {name} {m}"));
        let n = {
            let c = s.address_sets.entry(name.to_string()).or_insert(0);
            *c += 1;
            *c
        };
        if s.reject.contains(name) || (n > 1 && s.fail_restore_on.contains(name)) {
            return Err(MacrandomError::CommandExit {
                cmd: format!("ip link set dev {name} address {m}"),
                status: 2,
                stderr: "RTNETLINK answers: Cannot assign requested address".into(),
            });
        }
        if s.ignore.contains(name) {
            return Ok(());
        }
        if let Some(l) = s.links.iter_mut().find(|l| l.name == name) {
            l.address = Some(*m);
        }
        Ok(())
    }
    fn nm_running(&self) -> bool {
        self.0.borrow().nm
    }
    fn networkd_running(&self) -> bool {
        false
    }
    fn nm_devices(&self) -> Result<Vec<NmDevice>> {
        Ok(self.0.borrow().devices.clone())
    }
    fn nm_connection(&self, u: &str) -> Result<NmConnection> {
        self.0
            .borrow()
            .conns
            .get(u)
            .cloned()
            .ok_or_else(|| MacrandomError::Config(format!("no connection {u}")))
    }
    fn nm_set_cloned(&self, uuid: &str, _key: &str, value: &str) -> Result<()> {
        let mut s = self.0.borrow_mut();
        s.calls.push(format!("nm-set {uuid} {value}"));
        if s.nm_set_ignored {
            return Ok(());
        }
        if let Some(c) = s.conns.get_mut(uuid) {
            c.cloned_mac = value.into();
        }
        Ok(())
    }
    fn nm_up(&self, uuid: &str) -> Result<()> {
        let mut s = self.0.borrow_mut();
        s.calls.push(format!("nm-up {uuid}"));
        if s.nm_up_fails {
            return Err(MacrandomError::CommandExit {
                cmd: "nmcli connection up".into(),
                status: 4,
                stderr: "Connection activation failed".into(),
            });
        }
        let policy = s.conns.get(uuid).map(|c| c.cloned_mac.clone());
        let dev = s
            .devices
            .iter()
            .find(|d| d.connection_uuid.as_deref() == Some(uuid))
            .map(|d| d.device.clone());
        drop(s);
        if let Some(d) = dev {
            self.set_dev_state(&d, "connected");
            // Simulate NM applying the policy on activation.
            let mut s = self.0.borrow_mut();
            if let Some(l) = s.links.iter_mut().find(|l| l.name == d) {
                match policy.as_deref() {
                    Some("random") | Some("stable") => {
                        l.address = Some(MacAddress::new([0x06, 1, 2, 3, 4, 5]))
                    }
                    Some("permanent") => {
                        if let Some(p) = l.permaddr {
                            l.address = Some(p);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    fn settle(&self, _ms: u64) {}
    fn privileged_argv(&self, args: &[&str]) -> Vec<String> {
        std::iter::once("ip")
            .chain(args.iter().copied())
            .map(String::from)
            .collect()
    }
}
