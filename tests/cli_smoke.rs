//! CLI smoke tests — no root, no real interfaces (fake binaries on PATH).

mod common;

use common::Env;

fn ok(o: &std::process::Output) -> String {
    assert!(
        o.status.success(),
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn help_and_version() {
    let e = Env::new();
    let h = ok(&e.run(&["--help"]));
    for s in [
        "list",
        "randomize",
        "restore",
        "policy",
        "profile",
        "history",
        "preview",
    ] {
        assert!(h.contains(s), "missing {s}");
    }
    assert!(ok(&e.run(&["--version"])).contains("macrandom 0.2.0"));
}

#[test]
fn list_runs_without_root() {
    let e = Env::new();
    e.link(
        "enfake0",
        2,
        "02:00:00:00:00:01",
        Some("02:00:00:00:00:01"),
        true,
    );
    let out = ok(&e.run(&["list"]));
    assert!(out.contains("enfake0"));
    assert!(!out.contains("lo "), "lo is skipped by default");
    assert!(ok(&e.run(&["list", "--all"])).contains("lo"));
}

#[test]
fn missing_ip_is_dependency_error() {
    let e = Env::new();
    std::fs::remove_file(e.bin.join("ip")).unwrap();
    let o = e
        .cmd()
        .env("PATH", &e.bin)
        .args(["--json", "list"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["kind"], "error");
    assert_eq!(v["error"]["code"], "dependency_missing");
}

#[test]
fn randomize_requires_iface_or_all() {
    let e = Env::new();
    let o = e.run(&["randomize"]);
    assert_eq!(o.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--all"));
}

#[test]
fn randomize_lo_needs_force() {
    let e = Env::new();
    let o = e.run(&["--dry-run", "randomize", "lo"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&o.stderr).contains("default skip list"));
    let out = ok(&e.run(&["--dry-run", "randomize", "lo", "--force"]));
    assert!(out.contains("[dry-run]"));
    assert!(!e.calls().contains("link set"));
}

#[test]
fn unknown_interface_exit_2() {
    let e = Env::new();
    assert_eq!(e.run(&["randomize", "nosuchfake9"]).status.code(), Some(2));
}

#[test]
fn completions() {
    let e = Env::new();
    for sh in ["bash", "zsh", "fish"] {
        assert!(ok(&e.run(&["completions", sh])).contains("macrandom"));
    }
}

#[test]
fn global_flags_accepted() {
    let e = Env::new();
    ok(&e.run(&["--verbose", "--quiet", "status"]));
}

#[test]
fn bad_config_is_exit_6() {
    let e = Env::new();
    e.config(r#"{"schema_version": 99}"#);
    assert_eq!(e.run(&["status"]).status.code(), Some(6));
}
