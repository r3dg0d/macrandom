//! End-to-end tests of the real binary against fake `ip`/`nmcli`.
//! Covers verification, rollback, confirmation, locking, recovery records,
//! migration, NetworkManager policies, profiles, history and JSON shapes.

mod common;

use common::Env;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;

const W0: &str = "02:00:00:00:10:01";
const E0: &str = "02:00:00:00:20:01";
const E1: &str = "02:00:00:00:20:02";
const UUID: &str = "11111111-2222-3333-4444-555555555555";

fn wifi_env() -> Env {
    let e = Env::new();
    e.link("wlfake0", 3, W0, Some(W0), true);
    e.nm(
        "wlfake0",
        "wifi",
        UUID,
        "Example: Net",
        "802-11-wireless",
        "",
    );
    e
}

fn eth_env() -> Env {
    let e = Env::new();
    e.link("enfake0", 4, E0, Some(E0), true);
    e.link("enfake1", 5, E1, Some(E1), true);
    e
}

fn recovery(e: &Env) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(e.state_dir().join("recovery.json")).unwrap()).unwrap()
}

#[test]
fn list_json_has_widget_fields() {
    let e = wifi_env();
    let (code, v) = e.json(&["--json", "list"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema_version"], 2);
    assert_eq!(v["kind"], "interfaces");
    assert_eq!(v["backend"], "network_manager");
    let w = &v["interfaces"][0];
    assert_eq!(w["name"], "wlfake0");
    assert_eq!(w["kind"], "wifi");
    assert_eq!(w["current_mac"], W0);
    assert_eq!(w["permanent_mac"], W0);
    assert_eq!(w["permanent_mac_source"], "ethtool");
    assert_eq!(w["connection_status"], "connected");
    assert_eq!(w["original_mac_saved"], false);
    assert_eq!(w["recovery_status"], "none");
    assert_eq!(w["nm"]["managed"], true);
    assert_eq!(w["nm"]["connection_id"], "Example: Net");
    assert_eq!(w["nm"]["policy"], "default");
    assert_eq!(w["differs_from_permanent"], false);
}

#[test]
fn status_json_is_report_v1_with_legacy_keys_and_redaction() {
    let e = wifi_env();
    let (code, v) = e.json(&["--json", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "privsec.report/v1");
    assert_eq!(v["tool"], "macrandom");
    assert_eq!(v["version"], "0.2.0");
    assert_eq!(v["state"], "succeeded");
    for k in ["id", "kind", "started_at", "finished_at"] {
        assert!(v["operation"][k].is_string(), "operation.{k}");
    }
    assert!(!v["limitations"].as_array().unwrap().is_empty());
    // opsec-check compatibility
    assert_eq!(v["backend"], "network_manager");
    assert!(v["saved_originals"].as_array().unwrap().is_empty());
    let ids: Vec<&str> = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"mac.backend"));
    assert!(ids.contains(&"mac.iface.wlfake0.address"));
    assert!(ids.contains(&"mac.nm.wlfake0.policy"));
    for f in v["findings"].as_array().unwrap() {
        for k in ["id", "title", "severity", "status", "confidence"] {
            assert!(f[k].is_string(), "finding field {k}");
        }
    }
    let f = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == "mac.iface.wlfake0.address")
        .unwrap();
    assert_eq!(f["severity"], "attention_recommended");
    // NM default policy cannot be confirmed -> unverified, never a pass.
    let p = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == "mac.nm.wlfake0.policy")
        .unwrap();
    assert_eq!(p["status"], "unverified");
    let text = v.to_string();
    assert!(!text.contains(W0), "MACs must be redacted by default");
}

#[test]
fn disruptive_change_needs_yes_and_preview_changes_nothing() {
    let e = wifi_env();
    let (code, v) = e.json(&["--json", "--dry-run", "randomize", "wlfake0"]);
    assert_eq!(code, 0);
    assert_eq!(v["kind"], "plan");
    assert_eq!(v["outcome"], "preview");
    assert_eq!(v["disruptive"], true);
    assert_eq!(v["impact"][0]["will_drop"], true);
    assert_eq!(v["impact"][0]["connection_id"], "Example: Net");
    assert!(v["privileged_commands"][0]
        .as_str()
        .unwrap()
        .starts_with("ip link set dev wlfake0"));
    let (code, v2) = e.json(&["--json", "preview", "wlfake0"]);
    assert_eq!(code, 0);
    assert_eq!(v2["kind"], "plan");

    let (code, v) = e.json(&["--json", "randomize", "wlfake0"]);
    assert_eq!(code, 3, "non-interactive without --yes is refused");
    assert_eq!(v["outcome"], "not_confirmed");
    assert_eq!(e.addr("wlfake0"), W0);
    assert!(!e.calls().contains("link set"));
    assert!(!e.state_dir().join("recovery.json").exists());
}

#[test]
fn randomize_verify_then_restore_with_history() {
    let e = wifi_env();
    let (code, v) = e.json(&["--json", "--yes", "randomize", "wlfake0"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["outcome"], "succeeded");
    let r = &v["results"][0];
    assert_eq!(r["status"], "applied");
    assert_eq!(r["verified"], true);
    assert_eq!(r["reconnected"], true);
    let new = r["new_mac"].as_str().unwrap().to_string();
    assert_eq!(e.addr("wlfake0"), new);
    assert_eq!(r["read_back_mac"], new);
    // NM profile untouched without --persistent
    assert_eq!(e.cloned(UUID), "");

    let rec = recovery(&e);
    assert_eq!(rec["schema_version"], 2);
    let key = format!("perm:{W0}");
    assert_eq!(rec["interfaces"][&key]["original_mac"], W0);
    assert_eq!(rec["interfaces"][&key]["phase"], "applied");
    let mode = fs::metadata(e.state_dir().join("recovery.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let dmode = fs::metadata(e.state_dir()).unwrap().permissions().mode();
    assert_eq!(dmode & 0o777, 0o700);

    let (_, l) = e.json(&["--json", "list"]);
    assert_eq!(l["interfaces"][0]["original_mac_saved"], true);
    assert_eq!(l["interfaces"][0]["recovery_status"], "applied");
    assert_eq!(l["interfaces"][0]["differs_from_permanent"], true);

    let (code, v) = e.json(&["--json", "--yes", "restore", "wlfake0"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["results"][0]["status"], "restored");
    assert_eq!(e.addr("wlfake0"), W0);
    assert_eq!(recovery(&e)["interfaces"][&key]["phase"], "restored");

    let (_, h) = e.json(&["--json", "history"]);
    let ops: Vec<&str> = h["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["operation"].as_str().unwrap())
        .collect();
    assert_eq!(ops, vec!["randomize", "restore"]);
    assert!(!h.to_string().contains(W0), "history omits MACs by default");
}

#[test]
fn second_interface_failure_rolls_back_first() {
    let e = eth_env();
    e.flag("links/enfake1/reject");
    let (code, v) = e.json(&["--json", "--yes", "randomize", "--all"]);
    assert_eq!(code, 7, "{v}");
    assert_eq!(v["outcome"], "failed_rolled_back");
    assert_eq!(v["results"][0]["status"], "rolled_back");
    assert_eq!(v["results"][1]["status"], "rolled_back");
    assert_eq!(e.addr("enfake0"), E0);
    assert_eq!(e.addr("enfake1"), E1);
    assert!(e.net.join("links/enfake0/up").exists());
    assert!(e.net.join("links/enfake1/up").exists());
    let rec = recovery(&e);
    for r in rec["interfaces"].as_object().unwrap().values() {
        assert_eq!(r["phase"], "rolled_back");
    }
}

#[test]
fn silent_driver_rejection_is_reported_as_failure() {
    let e = eth_env();
    e.flag("links/enfake0/ignore");
    let o = e.run(&["--yes", "randomize", "enfake0"]);
    assert_eq!(o.status.code(), Some(7));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("driver did not apply"), "{err}");
}

#[test]
fn rollback_failure_exit_9_keeps_record() {
    let e = eth_env();
    e.flag("links/enfake1/reject");
    e.flag("links/enfake0/reject_after_first");
    let (code, v) = e.json(&["--json", "--yes", "randomize", "--all"]);
    assert_eq!(code, 9, "{v}");
    assert_eq!(v["outcome"], "recovery_needed");
    let rec = recovery(&e);
    let r0 = &rec["interfaces"][&format!("perm:{E0}")];
    assert_eq!(r0["phase"], "rollback_failed");
    assert_eq!(r0["original_mac"], E0);
    let (_, s) = e.json(&["--json", "status"]);
    assert!(s["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "mac.recovery.pending"));
}

#[test]
fn permission_denied_exit_4_and_nothing_changed() {
    let e = eth_env();
    e.flag("eperm");
    let o = e.run(&["--yes", "randomize", "enfake0"]);
    assert_eq!(
        o.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(e.addr("enfake0"), E0);
}

#[test]
fn lock_conflict_exit_8() {
    let e = eth_env();
    fs::create_dir_all(e.state_dir()).unwrap();
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(e.state_dir().join("operation.lock"))
        .unwrap();
    f.try_lock().unwrap();
    let o = e.run(&["--yes", "randomize", "enfake0"]);
    assert_eq!(o.status.code(), Some(8));
    assert_eq!(e.addr("enfake0"), E0);
    drop(f);
    assert_eq!(
        e.run(&["--yes", "randomize", "enfake0"]).status.code(),
        Some(0)
    );
}

#[test]
fn legacy_store_is_migrated_and_restorable_after_rename() {
    let e = Env::new();
    // Device was randomized by 0.1.x as "eth0"; it is now called enfake7.
    e.link("enfake7", 7, "02:00:00:00:99:99", Some(E0), true);
    let legacy = format!(
        r#"{{"interfaces":{{"eth0":{{"interface":"eth0","original_mac":"{E0}","permanent_mac":"{E0}","saved_at":"2026-01-01T00:00:00Z","last_randomized_to":"02:00:00:00:99:99"}}}}}}"#
    );
    let d = e.root().join("data/macrandom");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("original_macs.json"), &legacy).unwrap();
    let (_, s) = e.json(&["--json", "status", "--show-macs"]);
    assert!(s["migrated_from"]
        .as_str()
        .unwrap()
        .ends_with("original_macs.json"));
    assert_eq!(s["saved_originals"][0]["original_mac"], E0);
    assert_eq!(s["saved_originals"][0]["device_present"], true);
    let o = e.run(&["--yes", "restore", "enfake7"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(e.addr("enfake7"), E0);
    assert_eq!(
        fs::read_to_string(d.join("original_macs.json")).unwrap(),
        legacy
    );
    assert_eq!(recovery(&e)["schema_version"], 2);
}

#[test]
fn different_device_reusing_name_is_not_restored() {
    let e = eth_env();
    assert!(e.run(&["--yes", "randomize", "enfake0"]).status.success());
    // Unplug; a different adapter appears under the same name.
    fs::remove_dir_all(e.net.join("links/enfake0")).unwrap();
    e.link(
        "enfake0",
        9,
        "02:00:00:00:77:77",
        Some("02:00:00:00:77:77"),
        true,
    );
    let o = e.run(&["--yes", "restore", "enfake0"]);
    assert_eq!(
        o.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(e.addr("enfake0"), "02:00:00:00:77:77");
}

#[test]
fn persistent_records_and_restores_nm_original() {
    let e = wifi_env();
    fs::write(e.net.join("nm/conns").join(UUID).join("cloned"), "preserve").unwrap();
    let (code, v) = e.json(&["--json", "--yes", "randomize", "wlfake0", "--persistent"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["results"][0]["persistent_nm"], true);
    assert_eq!(e.cloned(UUID), v["results"][0]["new_mac"].as_str().unwrap());
    assert_eq!(
        recovery(&e)["nm_connections"][UUID]["original_value"],
        "preserve"
    );
    let (code, _) = e.json(&["--json", "--yes", "restore", "wlfake0"]);
    assert_eq!(code, 0);
    assert_eq!(
        e.cloned(UUID),
        "preserve",
        "original NM value, not 'permanent'"
    );
}

#[test]
fn reconnect_failure_rolls_back() {
    let e = wifi_env();
    e.flag("links/wlfake0/no_auto_reconnect");
    e.flag("nm/up_fails");
    let (code, v) = e.json(&["--json", "--yes", "randomize", "wlfake0"]);
    assert_eq!(code, 7, "{v}");
    assert_eq!(v["results"][0]["reconnected"], false);
    assert_eq!(e.addr("wlfake0"), W0);
}

#[test]
fn nm_policy_set_preview_apply_restore() {
    let e = wifi_env();
    let (code, p) = e.json(&[
        "--json",
        "--dry-run",
        "policy",
        "set",
        "stable",
        "--device",
        "wlfake0",
        "--reconnect",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        p["nm_changes"][0]["setting"],
        "802-11-wireless.cloned-mac-address"
    );
    assert_eq!(p["nm_changes"][0]["to"], "stable");
    assert_eq!(p["impact"][0]["will_drop"], true);
    assert_eq!(e.cloned(UUID), "");

    let (code, _) = e.json(&[
        "--json",
        "policy",
        "set",
        "stable",
        "--device",
        "wlfake0",
        "--reconnect",
    ]);
    assert_eq!(code, 3, "reconnect is disruptive");
    // Without --reconnect nothing drops: no confirmation needed.
    let (code, v) = e.json(&["--json", "policy", "set", "random", "--connection", UUID]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["reconnected"], serde_json::Value::Null);
    assert_eq!(e.cloned(UUID), "random");

    let (code, v) = e.json(&[
        "--json",
        "--yes",
        "policy",
        "set",
        "stable",
        "--device",
        "wlfake0",
        "--reconnect",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["device_address_check"], "verified");
    assert_eq!(e.cloned(UUID), "stable");

    let (_, s) = e.json(&["--json", "policy", "show"]);
    assert_eq!(s["connections"][0]["policy"], "stable");
    assert_eq!(s["connections"][0]["original_value_saved"], "");
    assert_eq!(s["connections"][0]["managed_by_macrandom"], true);

    let (code, v) = e.json(&[
        "--json",
        "policy",
        "restore",
        "--connection",
        "Example: Net",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(e.cloned(UUID), "", "back to unset/default");
}

#[test]
fn nm_policy_denied_by_polkit_is_exit_4() {
    let e = wifi_env();
    e.flag("nm/modify_denied");
    let o = e.run(&["policy", "set", "random", "--device", "wlfake0"]);
    assert_eq!(
        o.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("permission denied"));
    assert_eq!(e.cloned(UUID), "");
}

#[test]
fn profiles_add_list_apply() {
    let e = wifi_env();
    assert!(e
        .run(&["profile", "add", "home", "--connection", UUID, "--trusted"])
        .status
        .success());
    assert!(e
        .run(&[
            "profile",
            "add",
            "lab",
            "--interface",
            "wlfake0",
            "--mode",
            "local"
        ])
        .status
        .success());
    let (_, l) = e.json(&["--json", "profile", "list"]);
    assert_eq!(l["profiles"][0]["name"], "home");
    assert_eq!(l["profiles"][0]["action"]["policy"], "stable");
    assert_eq!(l["profiles"][1]["action"]["kind"], "runtime");
    let mode = fs::metadata(e.root().join("config/macrandom/profiles.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(e.run(&["profile", "apply", "home"]).status.success());
    assert_eq!(e.cloned(UUID), "stable");
    assert_eq!(e.run(&["profile", "apply", "lab"]).status.code(), Some(3));
    assert!(e
        .run(&["--yes", "profile", "apply", "lab"])
        .status
        .success());
    assert_ne!(e.addr("wlfake0"), W0);
    assert!(e.run(&["profile", "remove", "lab"]).status.success());
    assert_eq!(e.run(&["profile", "remove", "lab"]).status.code(), Some(6));
}

#[test]
fn history_retention_from_config() {
    let e = eth_env();
    e.config(r#"{"verify_settle_ms":0,"reconnect_timeout_secs":1,"history_max_entries":2}"#);
    for _ in 0..3 {
        assert!(e.run(&["--yes", "randomize", "enfake0"]).status.success());
    }
    let (_, h) = e.json(&["--json", "history"]);
    assert_eq!(h["entries"].as_array().unwrap().len(), 2);
}

#[test]
fn json_error_document_on_failure() {
    let e = eth_env();
    let (code, v) = e.json(&["--json", "restore", "enfake0"]);
    assert_eq!(code, 5);
    assert_eq!(v["kind"], "error");
    assert_eq!(v["error"]["code"], "no_saved_original");
}

#[test]
fn networkd_detected_via_no_ask_password_systemctl() {
    let e = eth_env();
    e.flag("networkd");
    let (code, v) = e.json(&["--json", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["systemd_networkd"], true);
    assert_eq!(v["backend"], "systemd_networkd");
    assert!(v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "mac.networkd.persistence"));
}

#[test]
fn read_only_commands_make_no_changes_and_never_ask() {
    let e = wifi_env();
    for args in [
        vec!["list", "--all"],
        vec!["status"],
        vec!["policy", "show"],
        vec!["history"],
        vec!["preview", "--all"],
        vec![
            "--dry-run",
            "policy",
            "set",
            "random",
            "--device",
            "wlfake0",
            "--reconnect",
        ],
        vec!["--dry-run", "restore", "--all"],
    ] {
        assert!(e.run(&args).status.success(), "{args:?}");
    }
    let calls = e.calls();
    assert!(!calls.contains("link set"), "{calls}");
    assert!(!calls.contains("connection modify"), "{calls}");
    assert!(!calls.contains("connection up"), "{calls}");
    assert!(
        !calls.contains(" --ask") && !calls.contains(" -a "),
        "{calls}"
    );
}
