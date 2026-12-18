//! A rollback keeps the packs' state you set (`lodestar_store::snapshots`,
//! `purge_for_restore`): the restored store starts with the store's pack
//! switches, overrides and applied versions, including values its own
//! release may not know (a version newer than it ships, a rule it doesn't
//! have), and starts without error, running its own version of each rule
//! and offering nothing as pending.

use lodestar_filter::PackRule;
use lodestar_filter::packs::manifest::Manifest;
use lodestar_filter::packs::upgrade::{APPLIED_KEYS, Condition, SEEDED_KEY, current_record};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_store::snapshots::purge_for_restore;
use lodestar_store::{Store, StoreConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_keeps_the_pack_state_a_newer_release_recorded() {
    let dir = tempfile::tempdir().unwrap();
    // The copy: every pack off, as an older store left them.
    let copy = dir.path().join("copy.db");
    let mut older = Store::open(&copy, StoreConfig::default()).unwrap();
    older.set_pack_switch("malware", false).unwrap();
    drop(older);

    // The store: malware on since, its record naming a version of MW-2
    // newer than this release ships and a rule it doesn't have, with an
    // override of each.
    let mut store = Store::open(dir.path().join("live.db"), StoreConfig::default()).unwrap();
    store.set_pack_switch("malware", true).unwrap();
    let mut record = current_record(&Manifest::builtin());
    record.0.insert("MW-2".into(), 99);
    record.0.insert("ZZ-9".into(), 1);
    let text = record.encode();
    store
        .write_pack_versions([Some(&text), Some(&text)], None)
        .unwrap();
    store
        .update_settings_text(&[(SEEDED_KEY, "1")], &[])
        .unwrap();
    store.set_pack_override("ZZ-9", Some("1\n1\nhide")).unwrap();
    store
        .set_pack_override("MW-2", Some("1\n99\ndrop"))
        .unwrap();
    assert_eq!(
        purge_for_restore(store.connection(), &copy, 1_800_000_000).unwrap(),
        Some(0)
    );
    drop(store);

    let restored = Store::open(&copy, StoreConfig::default()).unwrap();
    let config = PipelineConfig::default();
    let filter = config.filter.clone();
    let pipeline = Pipeline::start(config, restored, vec![]).await.unwrap();
    let e = filter.current();
    assert!(e.packs.is_on(PackRule::Mw1), "malware stays on");
    let m = Manifest::builtin();
    let mw2 = e.pack_versions.state(PackRule::Mw2);
    assert_eq!(mw2.apply, [m.entry(PackRule::Mw2).current().version]);
    assert!(
        e.pack_versions
            .conditions
            .contains(&Condition::Downgrade(PackRule::Mw2))
    );
    assert_eq!(
        e.pack_versions
            .pending()
            .map(|(r, _)| r)
            .collect::<Vec<_>>(),
        Vec::<PackRule>::new(),
        "nothing offered as new"
    );
    let store = pipeline.shutdown().await.unwrap();
    // What this release doesn't know is kept as it was.
    for key in APPLIED_KEYS {
        assert_eq!(store.setting_text(key).unwrap().as_deref(), Some(&text[..]));
    }
    let set = store.rule_set().unwrap();
    assert!(
        set.pack_overrides
            .iter()
            .any(|(rule, v)| rule == "ZZ-9" && v.as_deref() == Ok("1\n1\nhide"))
    );
}
