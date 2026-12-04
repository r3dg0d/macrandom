//! Test harness: fake `ip`, `nmcli`, `ethtool` and `systemctl` on PATH with
//! state in a temp dir, and isolated XDG directories. Interface names
//! (`wlfake0`, `enfake0`, ...) do not exist on real hosts, and the fakes
//! refuse any invocation they do not model.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct Env {
    pub tmp: tempfile::TempDir,
    pub net: PathBuf,
    pub bin: PathBuf,
}

impl Env {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let net = tmp.path().join("net");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(net.join("links")).unwrap();
        fs::create_dir_all(net.join("nm/devices")).unwrap();
        fs::create_dir_all(net.join("nm/conns")).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fakes");
        for f in ["ip", "nmcli", "ethtool", "systemctl"] {
            fs::copy(src.join(f), bin.join(f)).unwrap();
            fs::set_permissions(bin.join(f), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let e = Env { tmp, net, bin };
        e.config(r#"{"verify_settle_ms":0,"reconnect_timeout_secs":1}"#);
        e.link("lo", 1, "00:00:00:00:00:00", None, true);
        e
    }

    pub fn root(&self) -> &Path {
        self.tmp.path()
    }

    pub fn config(&self, json: &str) {
        let d = self.root().join("config/macrandom");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("config.json"), json).unwrap();
    }

    pub fn link(&self, name: &str, index: u32, addr: &str, perm: Option<&str>, up: bool) {
        let l = self.net.join("links").join(name);
        fs::create_dir_all(&l).unwrap();
        fs::write(l.join("index"), index.to_string()).unwrap();
        fs::write(l.join("address"), addr).unwrap();
        if let Some(p) = perm {
            fs::write(l.join("perm"), p).unwrap();
        }
        if up {
            fs::write(l.join("up"), "").unwrap();
        }
    }

    pub fn flag(&self, rel: &str) {
        let p = self.net.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }

    pub fn nm(&self, dev: &str, dtype: &str, uuid: &str, id: &str, ctype: &str, cloned: &str) {
        self.flag("nm/running");
        let d = self.net.join("nm/devices").join(dev);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("type"), dtype).unwrap();
        fs::write(d.join("state"), "connected").unwrap();
        fs::write(d.join("uuid"), uuid).unwrap();
        let c = self.net.join("nm/conns").join(uuid);
        fs::create_dir_all(&c).unwrap();
        fs::write(c.join("id"), id).unwrap();
        fs::write(c.join("type"), ctype).unwrap();
        fs::write(c.join("cloned"), cloned).unwrap();
    }

    pub fn addr(&self, name: &str) -> String {
        fs::read_to_string(self.net.join("links").join(name).join("address"))
            .unwrap()
            .trim()
            .to_string()
    }

    pub fn cloned(&self, uuid: &str) -> String {
        fs::read_to_string(self.net.join("nm/conns").join(uuid).join("cloned")).unwrap()
    }

    pub fn calls(&self) -> String {
        fs::read_to_string(self.net.join("calls")).unwrap_or_default()
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root().join("state/macrandom")
    }

    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_macrandom"));
        c.env(
            "PATH",
            format!(
                "{}:{}",
                self.bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("FAKE_NET_DIR", &self.net)
        .env("HOME", self.root().join("home"))
        .env("XDG_CONFIG_HOME", self.root().join("config"))
        .env("XDG_DATA_HOME", self.root().join("data"))
        .env("XDG_STATE_HOME", self.root().join("state"))
        .env("XDG_CACHE_HOME", self.root().join("cache"))
        .env_remove("RUST_LOG")
        .stdin(std::process::Stdio::null());
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    pub fn json(&self, args: &[&str]) -> (i32, serde_json::Value) {
        let o = self.run(args);
        let v = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout not JSON ({e}): {}\nstderr: {}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        });
        (o.status.code().unwrap_or(-1), v)
    }
}
