//! A pack-rule override that makes the packs hold more, and nothing less,
//! is recorded as such with the change (§20.6): a weakening one isn't.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lodestar_api::filters::{Change, FiltersApi};
use lodestar_filter::lists::SharedIps;
use lodestar_filter::packs::upgrade::{self, FRESH_KEY};
use lodestar_filter::{Core, CsList, Engine, Handle, HeldSet, Lists, Switches};
use lodestar_store::{Store, StoreConfig};
use serde_json::json;

fn api() -> (FiltersApi, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    store.update_settings_text(&[], &[FRESH_KEY]).unwrap();
    let engine = Engine::new(Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    ));
    let record = upgrade::current_record(&engine.manifest).encode();
    store
        .write_pack_versions([Some(&record), Some(&record)], Some(("malware", true)))
        .unwrap();
    let api = FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(Handle::new(engine)),
        held: Arc::new(HeldSet::default()),
        sealer: None,
        ips: Arc::new(SharedIps::default()),
        index: None,
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    };
    (api, dir)
}

/// Applies `change`, as the route does once any password it needs is
/// checked, and returns the store's count of changes that made the packs
/// hold more.
fn applied(api: &FiltersApi, change: serde_json::Value) -> i64 {
    let change: Change = serde_json::from_value(change).unwrap();
    let a = api.assess(&change, 5).unwrap();
    api.apply(&change, a, 5).unwrap();
    api.store.lock().unwrap().pack_scan_due().unwrap()
}

#[test]
fn an_override_that_strengthens_is_recorded_and_one_that_weakens_isnt() {
    let (api, _dir) = api();
    let start = api.store.lock().unwrap().pack_scan_due().unwrap();
    // The version a weakening override is confirmed against.
    let base = api
        .engine
        .current()
        .manifest
        .entry(lodestar_filter::PackRule::Mw2)
        .current()
        .version;
    let set = |action: &str, unless: Option<&str>| json!({ "op": "set_pack_override", "rule": "MW-2", "action": action, "unless": unless, "base": base });
    let remove = json!({ "op": "remove_pack_override", "rule": "MW-2" });
    // MW-2 hides: drop is heavier.
    assert_eq!(applied(&api, set("drop", None)), start + 1, "heavier");
    assert_eq!(applied(&api, remove.clone()), start + 1, "back to hide");
    assert_eq!(applied(&api, set("flag", None)), start + 1, "lighter");
    assert_eq!(applied(&api, remove), start + 2, "back to hide from flag");
    assert_eq!(
        applied(&api, set("hide", Some("group:trusted"))),
        start + 2,
        "an unless"
    );
    // SP-3 and SP-4 read what the writer counts at commit: no scan.
    for rule in ["SP-3", "SP-4"] {
        let base = api
            .engine
            .current()
            .manifest
            .entry(lodestar_filter::PackRule::from_id(rule).unwrap())
            .current()
            .version;
        let drop =
            json!({ "op": "set_pack_override", "rule": rule, "action": "drop", "base": base });
        assert_eq!(applied(&api, drop), start + 2, "{rule}");
    }
}
