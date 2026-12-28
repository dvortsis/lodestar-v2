//! Stored source states are enforced (a source that isn't enabled isn't
//! run), and the consent rule for enabling one (§18.1, §18.7, §18.9): no
//! class's condition can be skipped by enabling, by a crash during first
//! registration, or by a restart.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lodestar_dht::node::Intensity;
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::control::{SourceChange, SourceError};
use lodestar_pipeline::{Control, Pipeline, PipelineConfig};
use lodestar_sources::consent::{self, Ack, Secret, SecretStore, SourceCredentials};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx,
    SourcePlugin,
};
use lodestar_store::{SourceState, Store, StoreConfig};

/// Records whether it ran.
struct Probe {
    manifest: Manifest,
    ran: Arc<AtomicBool>,
}

fn probe(id: &'static str, consent: Consent) -> (Arc<Probe>, Arc<AtomicBool>) {
    probe_with(id, consent, false)
}

fn probe_with(
    id: &'static str,
    consent: Consent,
    enabled_by_default: bool,
) -> (Arc<Probe>, Arc<AtomicBool>) {
    let ran = Arc::new(AtomicBool::new(false));
    let p = Probe {
        manifest: Manifest {
            id,
            name: id,
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::High,
            consent,
            default_priority: Priority::Low,
            enabled_by_default,
            always_adult: false,
            finds_private: false,
        },
        ran: ran.clone(),
    };
    (Arc::new(p), ran)
}

/// What [`Probe`] and [`Ticker`] declare: a required `api_key`, and 17
/// optional names so the 16-credential cap can still be reached through
/// declared names (X-consent-gate-lift r2 refuses undeclared ones).
static PROBE_CREDENTIALS: [lodestar_sources::consent::CredentialSpec; 18] = [
    lodestar_sources::consent::CredentialSpec {
        name: "api_key",
        label: "API key",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: true,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k0",
        label: "Key 0",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k1",
        label: "Key 1",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k2",
        label: "Key 2",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k3",
        label: "Key 3",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k4",
        label: "Key 4",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k5",
        label: "Key 5",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k6",
        label: "Key 6",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k7",
        label: "Key 7",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k8",
        label: "Key 8",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k9",
        label: "Key 9",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k10",
        label: "Key 10",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k11",
        label: "Key 11",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k12",
        label: "Key 12",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k13",
        label: "Key 13",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k14",
        label: "Key 14",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k15",
        label: "Key 15",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
    lodestar_sources::consent::CredentialSpec {
        name: "k16",
        label: "Key 16",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: false,
    },
];

static PROBE_POLICY: lodestar_sources::Policy = lodestar_sources::Policy {
    credentials: &PROBE_CREDENTIALS,
    ..lodestar_sources::Policy::STRICT
};

impl SourcePlugin for Probe {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn policy(&self) -> &lodestar_sources::Policy {
        &PROBE_POLICY
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        self.ran.store(true, Ordering::SeqCst);
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

struct NoFetch;

impl Fetcher for NoFetch {
    fn fetch(
        &self,
        _peer: SocketAddr,
        _key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        Box::pin(async { Err(FailureKind::Refused) })
    }
}

#[tokio::test]
async fn sources_that_arent_enabled_dont_run_and_consent_gates_enabling() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let off = store.register_source("off", "1", 0).unwrap();
    store.set_source_state(off, SourceState::Disabled).unwrap();
    let held = store.register_source("held", "1", 0).unwrap();
    store.set_source_state(held, SourceState::Paused).unwrap();
    drop(store);

    let (on, on_ran) = probe_with("on", Consent::None, true);
    // New, and off by default: registered disabled, so never run.
    let (fresh, fresh_ran) = probe("fresh", Consent::Overlay);
    let (disabled, off_ran) = probe("off", Consent::Restricted);
    let (paused, held_ran) = probe("held", Consent::External);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![on, fresh, disabled, paused],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    until("the None source runs", || on_ran.load(Ordering::SeqCst)).await;
    assert!(!fresh_ran.load(Ordering::SeqCst), "off by default");
    assert!(
        !off_ran.load(Ordering::SeqCst),
        "a disabled source is skipped"
    );
    assert!(
        !held_ran.load(Ordering::SeqCst),
        "a paused source is skipped"
    );
    let statuses = pipeline.sources();
    let by = |id: &str| statuses.iter().find(|s| s.plugin == id).unwrap();
    assert!(by("on").enabled && by("on").running);
    assert!(!by("off").enabled && !by("off").running);
    assert!(!by("held").enabled && !by("held").running);
    assert!(!by("fresh").enabled);

    let control_store = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let control = Control::start(
        pipeline.monitor(),
        None,
        control_store,
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    // Restricted and Overlay open once the user accepts exactly the
    // current text version and addresses, with the password
    // (X-consent-gate-lift). External stays behind the gate in this
    // version. Every other request is refused, and a refusal writes
    // nothing.
    let enable = |consent, version: Option<String>, password_confirmed| SourceChange {
        enabled: Some(true),
        consent,
        consent_version: version,
        password_confirmed,
        ..SourceChange::default()
    };
    let fresh_id = pipeline
        .sources()
        .iter()
        .find(|s| s.plugin == "fresh")
        .unwrap()
        .id;
    let view_of = |control: &Control, id| {
        control
            .sources()
            .unwrap()
            .into_iter()
            .find(|v| v.status.id == id)
            .unwrap()
    };
    let gated = |r: &Result<_, SourceError>| {
        matches!(
            r,
            Err(SourceError::Invalid { field: "enabled", reason })
                if reason == lodestar_pipeline::control::CONSENT_GATE_REASON
        )
    };
    {
        let m = probe("held", Consent::External).0.manifest.clone();
        let version = consent::version(&m);
        for (c, v) in [
            (None, None),
            (Some(Consent::External), Some(version.clone())),
        ] {
            for password in [false, true] {
                let r = control
                    .update_source(held, enable(c, v.clone(), password))
                    .await;
                assert!(gated(&r), "held: {c:?} {v:?} {password}: {r:?}");
            }
        }
        // A stored acknowledgement doesn't open it either.
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        store
            .enable_source(held, Some(&Ack::of(&m).encode()))
            .unwrap();
        store.set_source_state(held, SourceState::Paused).unwrap();
        drop(store);
        assert_eq!(view_of(&control, held).need, None);
        let r = control.update_source(held, enable(None, None, true)).await;
        assert!(gated(&r), "held with a record: {r:?}");
        assert_ne!(view_of(&control, held).state, SourceState::Enabled);
    }
    for (id, plugin, class) in [
        (off, "off", Consent::Restricted),
        (fresh_id, "fresh", Consent::Overlay),
    ] {
        let m = probe(plugin, class).0.manifest.clone();
        let version = consent::version(&m);
        let stale = version.replacen("t2", "t1", 1);
        assert_ne!(stale, version);
        for (c, v) in [
            (None, None),
            (Some(class), None),
            (Some(class), Some("0-0000000000000000".to_owned())),
            (Some(class), Some(stale.clone())),
            (Some(class), Some(String::new())),
            (Some(Consent::None), Some(version.clone())),
            (Some(Consent::Account), Some(version.clone())),
        ] {
            for password in [false, true] {
                let r = control
                    .update_source(
                        id,
                        SourceChange {
                            priority: Some(Priority::Max),
                            ..enable(c, v.clone(), password)
                        },
                    )
                    .await;
                assert!(
                    matches!(&r, Err(SourceError::ConsentRequired { class: k, version: w })
                        if *k == class && *w == version),
                    "{plugin}: {c:?} {v:?} {password}: {r:?}"
                );
            }
        }
        if consent::needs_password(class) {
            let r = control
                .update_source(id, enable(Some(class), Some(version.clone()), false))
                .await;
            assert!(
                matches!(r, Err(SourceError::PasswordRequired)),
                "{plugin}: {r:?}"
            );
        }
        // Nothing was saved by any of those.
        let view = view_of(&control, id);
        assert_ne!(view.state, SourceState::Enabled, "{plugin}");
        assert_eq!(view.priority, Priority::Low, "{plugin}");
        assert!(view.need.is_some(), "{plugin}: still asks");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        assert_eq!(store.source_consent(plugin).unwrap(), None, "{plugin}");
        drop(store);
        // Accepted: the exact version, and the password where it's asked.
        let view = control
            .update_source(id, enable(Some(class), Some(version.clone()), true))
            .await
            .unwrap();
        assert_eq!(view.state, SourceState::Enabled, "{plugin}");
        assert_eq!(view.need, None, "{plugin}");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        assert_eq!(
            store.source_consent(plugin).unwrap(),
            Some(Ack::of(&m).encode()),
            "{plugin}: the record is the class, the version shown and accepted"
        );
    }
    // Turned off, then on again: the stored acknowledgement covers the
    // text, so it asks only for the password.
    for (id, class) in [(off, Consent::Restricted), (fresh_id, Consent::Overlay)] {
        control
            .update_source(
                id,
                SourceChange {
                    enabled: Some(false),
                    ..SourceChange::default()
                },
            )
            .await
            .unwrap();
        let r = control.update_source(id, enable(None, None, false)).await;
        if consent::needs_password(class) {
            assert!(matches!(r, Err(SourceError::PasswordRequired)), "{r:?}");
            let view = control
                .update_source(id, enable(None, None, true))
                .await
                .unwrap();
            assert_eq!(view.state, SourceState::Enabled);
        } else {
            assert_eq!(r.unwrap().state, SourceState::Enabled);
        }
    }
    // Disabling needs no consent, even for a gated source a build before
    // this one left on; an unknown id is refused.
    Store::open(&db, StoreConfig::default())
        .unwrap()
        .enable_source(held, None)
        .unwrap();
    let view = control
        .update_source(
            held,
            SourceChange {
                enabled: Some(false),
                priority: Some(Priority::Max),
                ..SourceChange::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (view.state, view.priority),
        (SourceState::Disabled, Priority::Max)
    );
    assert!(matches!(
        control
            .update_source(
                lodestar_store::SourceId::new(40).unwrap(),
                SourceChange::default()
            )
            .await,
        Err(SourceError::Unknown)
    ));
    let store = pipeline.shutdown().await.unwrap();
    drop(store);

    // At the next start the stored states, the acceptance and the saved
    // priority hold: the accepted Restricted source runs, the one turned
    // off doesn't.
    let (on, on_ran) = probe_with("on", Consent::None, true);
    let (disabled, off_ran) = probe("off", Consent::Restricted);
    let (paused, held_ran) = probe("held", Consent::External);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![on, disabled, paused],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    until("the None source runs", || on_ran.load(Ordering::SeqCst)).await;
    until("the accepted source runs", || {
        off_ran.load(Ordering::SeqCst)
    })
    .await;
    assert!(!held_ran.load(Ordering::SeqCst), "turned off");
    let statuses = pipeline.sources();
    let by = |id: &str| statuses.iter().find(|s| s.plugin == id).unwrap();
    assert!(by("off").enabled);
    assert_eq!(by("held").priority, Priority::Max, "the saved priority");
    assert!(!by("held").enabled);
    pipeline.shutdown().await.unwrap();
}

/// The stored state of `plugin`.
fn stored(db: &std::path::Path, plugin: &str) -> SourceState {
    Store::open(db, StoreConfig::default())
        .unwrap()
        .sources()
        .unwrap()
        .into_iter()
        .find(|r| r.plugin == plugin)
        .unwrap()
        .state
}

#[tokio::test]
async fn first_registration_is_one_write_so_a_crash_cant_leave_a_gated_source_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    // The "crash": no write after the registration's own can change a
    // source's state. Before SRC-4 a new plugin was inserted enabled and
    // disabled by a second write, which this refuses.
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER crash BEFORE UPDATE OF state ON main.sources \
             BEGIN SELECT RAISE(ABORT, 'crashed'); END;",
        )
        .unwrap();
    let mut plugins: Vec<Arc<dyn SourcePlugin>> = Vec::new();
    let mut ran = Vec::new();
    for (id, class) in [
        ("ext", Consent::External),
        ("acct", Consent::Account),
        ("restr", Consent::Restricted),
        ("over", Consent::Overlay),
    ] {
        // Even one that says it's on by default.
        let (p, r) = probe_with(id, class, true);
        plugins.push(p);
        ran.push(r);
    }
    let (on, on_ran) = probe_with("on", Consent::None, true);
    plugins.push(on);
    let pipeline =
        Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
            .await
            .unwrap();
    until("the None source runs", || on_ran.load(Ordering::SeqCst)).await;
    for s in pipeline.sources() {
        assert_eq!(s.enabled, s.plugin == "on", "{}", s.plugin);
    }
    assert!(ran.iter().all(|r| !r.load(Ordering::SeqCst)));
    drop(pipeline.shutdown().await.unwrap());
    // What's on disk after the crash: registered, and off.
    for id in ["ext", "acct", "restr", "over"] {
        assert_eq!(stored(&db, id), SourceState::Disabled, "{id}");
    }
    assert_eq!(stored(&db, "on"), SourceState::Enabled);
}

#[tokio::test]
async fn a_restart_switches_off_a_source_whose_condition_no_longer_holds() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let classes = [
        ("ext", Consent::External),
        ("acct", Consent::Account),
        ("restr", Consent::Restricted),
        ("over", Consent::Overlay),
        ("current", Consent::Restricted),
        ("ext_current", Consent::External),
        ("acct_ready", Consent::Account),
        ("draft", Consent::Overlay),
        ("moved", Consent::Restricted),
        ("rereg", Consent::Overlay),
    ];
    // Kept on: an accepted acknowledgement of exactly what's shown now, of
    // a class the gate passes. `ext_current` is External, which stays
    // behind the gate in this version.
    // `acct_ready` is an Account source with its credentials stored.
    let kept_on = ["on", "current", "rereg", "acct_ready"];
    let acks = {
        // Enabled some other way (an older build, a hand edit, an import
        // that registered it): no record, or a stale one.
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for (id, _) in classes {
            // `rereg` was registered by an older plugin version: the new
            // version re-registers it, and its acceptance still holds
            // (consent covers the class, text and addresses, not the
            // plugin's version).
            let version = if id == "rereg" { "0" } else { "1" };
            store.register_source(id, version, 0).unwrap();
        }
        let row = |store: &Store, plugin: &str| {
            store
                .sources()
                .unwrap()
                .into_iter()
                .find(|r| r.plugin == plugin)
                .unwrap()
                .id
        };
        let ack = |plugin, class| Ack::of(&probe(plugin, class).0.manifest);
        let stale = Ack {
            version: "0-0000000000000000".into(),
            ..ack("restr", Consent::Restricted)
        };
        let id = row(&store, "restr");
        store.enable_source(id, Some(&stale.encode())).unwrap();
        let mut acks = Vec::new();
        for (plugin, class) in [
            ("current", Consent::Restricted),
            ("ext_current", Consent::External),
            ("rereg", Consent::Overlay),
        ] {
            let id = row(&store, plugin);
            let a = ack(plugin, class).encode();
            store.enable_source(id, Some(&a)).unwrap();
            acks.push((plugin, a));
        }
        // An acceptance of the text before this one (SRC-4's draft, the
        // only text a build before the gate could record): the text
        // version moved on, so it's switched off until the new one is
        // accepted. The record is kept.
        let draft = Ack {
            version: ack("draft", Consent::Overlay)
                .version
                .replacen("t2", "t1", 1),
            ..ack("draft", Consent::Overlay)
        };
        assert!(draft.version.starts_with("t1"));
        let id = row(&store, "draft");
        store.enable_source(id, Some(&draft.encode())).unwrap();
        acks.push(("draft", draft.encode()));
        // An acceptance of another address list: the plugin contacts
        // something it didn't when it was accepted.
        let moved = Ack {
            version: format!("t2 {}:https://old.example", "https://old.example".len()),
            ..ack("moved", Consent::Restricted)
        };
        let id = row(&store, "moved");
        store.enable_source(id, Some(&moved.encode())).unwrap();
        // An Account source with its credentials stays on: they are its
        // condition.
        let ready = row(&store, "acct_ready");
        store
            .update_source_secrets(ready, &[("api_key", b"sealed")], &[], None)
            .unwrap();
        store.enable_source(ready, None).unwrap();
        // A declined one counts as none.
        let over = row(&store, "over");
        let declined = Ack {
            accepted: false,
            ..ack("over", Consent::Overlay)
        };
        store.enable_source(over, Some(&declined.encode())).unwrap();
        // SOCKS5 credentials alone don't make an Account source ready.
        let acct = row(&store, "acct");
        store
            .update_source_secrets(acct, &[(consent::SOCKS5_USERNAME, b"sealed")], &[], None)
            .unwrap();
        acks
    };
    let mut plugins: Vec<Arc<dyn SourcePlugin>> = Vec::new();
    let mut ran = Vec::new();
    for (id, class) in classes {
        let (p, r) = probe(id, class);
        plugins.push(p);
        ran.push((id, r));
    }
    // A None source, on by default, shows the start has run its sources.
    let (on, on_ran) = probe_with("on", Consent::None, true);
    plugins.push(on);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        plugins,
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    until("the None source runs", || on_ran.load(Ordering::SeqCst)).await;
    until("the accepted sources run", || {
        ran.iter()
            .filter(|(id, _)| kept_on.contains(id))
            .all(|(_, r)| r.load(Ordering::SeqCst))
    })
    .await;
    for s in pipeline.sources() {
        assert_eq!(s.enabled, kept_on.contains(&s.plugin), "{}", s.plugin);
    }
    for (id, r) in &ran {
        if !kept_on.contains(id) {
            assert!(!r.load(Ordering::SeqCst), "{id} ran");
        }
    }
    drop(pipeline.shutdown().await.unwrap());
    for (id, _) in classes {
        let want = if kept_on.contains(&id) {
            SourceState::Enabled
        } else {
            SourceState::Disabled
        };
        assert_eq!(stored(&db, id), want, "{id}");
    }
    // The acknowledgements and credentials are kept.
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    for (plugin, a) in acks {
        assert_eq!(store.source_consent(plugin).unwrap(), Some(a), "{plugin}");
    }
    assert_eq!(
        store.source_secret_names("acct_ready").unwrap(),
        ["api_key"]
    );
}

#[tokio::test]
async fn an_account_source_needs_credentials_and_losing_them_disables_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (acct, _) = probe("acct", Consent::Account);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![acct],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let id = pipeline.sources()[0].id;
    let store = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let control = Control::start(
        pipeline.monitor(),
        None,
        store.clone(),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let creds =
        SourceCredentials::with_keys(store.clone(), Arc::new(SecretStore::from_key(&[3; 32])));
    let on = SourceChange {
        enabled: Some(true),
        // Neither an acknowledgement of any class nor the password stands
        // in for them.
        consent: Some(Consent::Account),
        shown: Some(control.sources().unwrap()[0].addresses.clone()),
        password_confirmed: true,
        ..SourceChange::default()
    };
    assert!(matches!(
        control.update_source(id, on.clone()).await,
        Err(SourceError::CredentialsRequired)
    ));
    let need = |control: &Control| {
        control
            .sources()
            .unwrap()
            .into_iter()
            .find(|v| v.status.id == id)
            .unwrap()
            .need
    };
    assert_eq!(need(&control), Some(consent::Need::Credentials));
    // A bad name is refused, naming no value.
    let bad = control
        .update_credentials(
            id,
            &creds,
            vec![("Bad Name".into(), Some(Secret::new("v")))],
        )
        .await;
    assert!(matches!(bad, Err(SourceError::Credential(_))));
    // A name the plugin doesn't declare is refused too, and nothing is
    // stored: a typo can't stand in for `api_key` (X-consent-gate-lift r2).
    for typo in ["apikey", "api_key_", "token"] {
        let r = control
            .update_credentials(id, &creds, vec![(typo.into(), Some(Secret::new("v")))])
            .await;
        assert!(
            matches!(
                r,
                Err(SourceError::Credential(
                    consent::CredentialRefusal::Undeclared
                ))
            ),
            "{typo}: {r:?}"
        );
    }
    assert!(
        store
            .lock()
            .unwrap()
            .source_secret_names("acct")
            .unwrap()
            .is_empty()
    );
    // Removing an undeclared name is allowed (one an older build stored).
    control
        .update_credentials(id, &creds, vec![("token".into(), None)])
        .await
        .unwrap();
    let view = control
        .update_credentials(
            id,
            &creds,
            vec![("api_key".into(), Some(Secret::new("the-key-value")))],
        )
        .await
        .unwrap();
    assert_eq!(view.credentials, ["api_key"]);
    assert_eq!(view.need, None);
    assert!(!format!("{view:?}").contains("the-key-value"));
    assert_eq!(
        creds.get("acct", "api_key").unwrap().unwrap().expose(),
        "the-key-value"
    );
    assert_eq!(need(&control), None);
    // With them stored, the password is still asked, every time.
    let bare = SourceChange {
        password_confirmed: false,
        ..on.clone()
    };
    for _ in 0..2 {
        assert!(matches!(
            control.update_source(id, bare.clone()).await,
            Err(SourceError::PasswordRequired)
        ));
        assert_eq!(stored(&db, "acct"), SourceState::Disabled);
        let view = control.update_source(id, on.clone()).await.unwrap();
        assert_eq!(view.state, SourceState::Enabled);
        let off = SourceChange {
            enabled: Some(false),
            ..SourceChange::default()
        };
        control.update_source(id, off).await.unwrap();
    }
    // Removing the credential it needs disables it in the same write.
    control.update_source(id, on).await.unwrap();
    assert_eq!(stored(&db, "acct"), SourceState::Enabled);
    let view = control
        .update_credentials(id, &creds, vec![("api_key".into(), None)])
        .await
        .unwrap();
    assert_eq!(view.state, SourceState::Disabled);
    assert!(view.credentials.is_empty());
    // At most 16.
    let many = (0..17)
        .map(|i| (format!("k{i}"), Some(Secret::new("v"))))
        .collect();
    assert!(matches!(
        control.update_credentials(id, &creds, many).await,
        Err(SourceError::Credential(consent::CredentialRefusal::TooMany))
    ));
    pipeline.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_event_write_still_applies_the_change() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (on, _) = probe_with("on", Consent::None, true);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![on],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let control_store = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let control = Control::start(
        pipeline.monitor(),
        None,
        control_store.clone(),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    // Every events write now fails.
    control_store
        .lock()
        .unwrap()
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_events BEFORE INSERT ON main.events \
             BEGIN SELECT RAISE(ABORT, 'events refused'); END;",
        )
        .unwrap();

    assert!(control.set_paused(true).await, "applied despite the error");
    assert!(control.status().paused);
    assert_eq!(control.rates(), (None, None), "paused: a gap");
    assert!(control.note_intensity(Intensity::Aggressive).await);
    // Nothing was recorded, and a repeat is still a no-op.
    assert!(!control.set_paused(true).await);
    assert!(!control.note_intensity(Intensity::Aggressive).await);
    use lodestar_pipeline::event::{INTENSITY, PAUSE, RESUME};
    let recorded = |kinds: &[u32]| control_store.lock().unwrap().last_event(kinds).unwrap();
    assert_eq!(recorded(&[PAUSE, RESUME, INTENSITY]), None);
    // Once writes work again, the next change is recorded as usual.
    control_store
        .lock()
        .unwrap()
        .connection()
        .execute_batch("DROP TRIGGER temp.no_events;")
        .unwrap();
    assert!(control.set_paused(false).await);
    assert_eq!(recorded(&[PAUSE, RESUME]).map(|e| e.kind), Some(RESUME));
    pipeline.shutdown().await.unwrap();
}

/// Emits what the test sends it, as a discovery source.
struct Scripted {
    manifest: Manifest,
    rx: Mutex<Option<tokio::sync::mpsc::Receiver<lodestar_sources::Found>>>,
}

impl SourcePlugin for Scripted {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let mut rx = self.rx.lock().unwrap().take().expect("run once");
        Box::pin(async move {
            loop {
                tokio::select! {
                    _ = ctx.shutdown.requested() => return Ok(()),
                    Some(f) = rx.recv() => {
                        ctx.emitter.emit(f).await.map_err(|_| PluginError("closed".into()))?;
                    }
                }
            }
        })
    }
}

/// Polls `done` every 25 ms for at most 20 s.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Lookups the pool held during a pause reach a DHT that has already
/// resumed: none is refused as paused, so none waits out a back-off. The
/// old pool-first resume lost this only in a narrow scheduling window, so
/// this guards the end-to-end behaviour; the DHT-first order in
/// `apply_paused` is what rules the race out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_sends_no_lookup_to_a_still_paused_dht() {
    resume_reaches_a_running_dht(false).await;
}

/// The same with coordinated admission (CR-ADM): the paused pool's keys
/// wait for permits instead, and resuming still asks only a running DHT,
/// so no permitted request is refused as paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_coordinated_resume_sends_no_lookup_to_a_still_paused_dht() {
    resume_reaches_a_running_dht(true).await;
}

async fn resume_reaches_a_running_dht(coordinated: bool) {
    use lodestar_pipeline::DhtSource;
    use lodestar_sources::{Found, PoolConfig};
    const KEYS: u8 = 16;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let dht = Arc::new(DhtSource::new(lodestar_dht::node::Config {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        bootstrap: vec![],
        ..lodestar_dht::node::Config::default()
    }));
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let keys = Arc::new(Scripted {
        manifest: Manifest {
            id: "keys",
            name: "keys",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::Low,
            consent: Consent::None,
            default_priority: Priority::Normal,
            enabled_by_default: true,
            always_adult: false,
            finds_private: false,
        },
        rx: Mutex::new(Some(rx)),
    });
    let config = PipelineConfig {
        pool: PoolConfig {
            lookup_wait: std::time::Duration::from_secs(600),
            retry_backoff: std::time::Duration::from_secs(3600),
            coordinated_admission: coordinated,
            finder_capacity: lodestar_dht::node::PEER_REQUEST_CAPACITY,
            ..PoolConfig::default()
        },
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(
        config,
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![dht.clone(), keys],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let control = Control::start(
        pipeline.monitor(),
        Some(dht.clone()),
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    until("the DHT runs", || dht.stats().is_some()).await;
    assert!(control.set_paused(true).await);
    for n in 1..=KEYS {
        tx.send(Found::key(InfoHash([n; 20]), 0)).await.unwrap();
    }
    let pool = pipeline.pool_stats();
    until("the paused pool holds every lookup", || {
        let held = if coordinated {
            &pool.admission_waiters
        } else {
            &pool.lookup_backlog
        };
        held.load(Ordering::Relaxed) == u64::from(KEYS)
    })
    .await;
    assert!(control.set_paused(false).await);
    // The DHT's stats refresh each second.
    until("every lookup admitted", || {
        dht.stats()
            .is_some_and(|s| s.peer_admitted >= u64::from(KEYS))
    })
    .await;
    let s = dht.stats().unwrap();
    assert_eq!(s.peer_rejected_paused, 0, "a lookup reached a paused DHT");
    assert_eq!(pool.lookup_unaccepted.load(Ordering::Relaxed), 0);
    assert_eq!(pool.admission_refusals[0].load(Ordering::Relaxed), 0);
    if coordinated {
        assert_eq!(s.peer_rejected, 0, "a permitted request was refused");
    }
    pipeline.shutdown().await.unwrap();
}

/// Fetches its one endpoint through its kit once, and records the result.
struct Fetches {
    manifest: Manifest,
    result: Arc<Mutex<Option<Result<u16, lodestar_sources::HttpError>>>>,
}

impl SourcePlugin for Fetches {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            let r = ctx
                .kit
                .http
                .send(&lodestar_sources::Request::get("https://feed.example/rss"))
                .await
                .map(|r| r.status);
            *self.result.lock().unwrap() = Some(r);
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// A source's saved SOCKS5 route is what its plugin's requests take: with
/// the proxy down, the kill switch refuses them (as its own error, so the
/// host isn't backed off), and the Sources view and its counters say so.
/// Changing the route needs the password; agents and the schedule are
/// checked against the plugin and saved.
#[tokio::test]
async fn a_source_runs_on_its_saved_egress_and_its_settings_are_checked() {
    use lodestar_pipeline::control::{EgressSetting, egress_warnings};
    use lodestar_sources::{
        DownReason, Egress, EgressFactory, Endpoint, ProxySpec, RouteState, SocksDns, Window,
    };
    use lodestar_store::SourceSetting;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    // A port nothing listens on: the stand-in for a VPN proxy that's down.
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let saved = EgressSetting::Socks5(ProxySpec {
        host: "127.0.0.1".into(),
        port: dead.port(),
        dns: Some(SocksDns::Proxy),
    });
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let id = store
        .register_source_as("feed", "1", SourceState::Enabled, 0)
        .unwrap();
    store
        .set_source_settings(id, &[(SourceSetting::Egress, Some(&saved.encode()))])
        .unwrap();
    drop(store);

    let result = Arc::new(Mutex::new(None));
    let plugin = Arc::new(Fetches {
        manifest: Manifest {
            id: "feed",
            name: "Feed",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[Endpoint {
                protocol: "https",
                host: "feed.example",
            }],
            risk: Risk::Low,
            consent: Consent::None,
            default_priority: Priority::Normal,
            enabled_by_default: true,
            always_adult: false,
            finds_private: false,
        },
        result: result.clone(),
    });
    let config = PipelineConfig {
        egress: Some(EgressFactory::new(Arc::new(
            lodestar_sources::egress::NoCredentials,
        ))),
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(
        config,
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![plugin],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    until("the plugin's request", || result.lock().unwrap().is_some()).await;
    let got = result.lock().unwrap().take().unwrap();
    assert!(
        matches!(got, Err(lodestar_sources::HttpError::EgressDown(_))),
        "{got:?}"
    );
    let status = pipeline.sources().into_iter().next().unwrap();
    let live = status.egress.clone().unwrap();
    assert_eq!(
        live.status.state,
        RouteState::Down(DownReason::ProxyUnreachable)
    );
    assert_eq!(live.status.counters.kill_switch_refusals, 1);
    assert_eq!(live.status.counters.answered, 0);
    // The proxy resolves names, as chosen.
    assert_eq!(
        live.route,
        Some(Egress::Socks5 {
            proxy: dead,
            dns: SocksDns::Proxy
        })
    );
    assert_eq!(live.setting, Ok(saved.clone()));
    // Proxy DNS on a proxy on this machine: the trade is named.
    assert_eq!(
        egress_warnings(&Ok(saved.clone()), Some(&live), false, status.auto_dns),
        [lodestar_pipeline::control::WARN_LAN_PROXY_DNS]
    );
    // Left on `auto`, Lodestar resolves names, and nothing is warned.
    assert_eq!(status.auto_dns, SocksDns::Local);
    let auto = EgressSetting::Socks5(ProxySpec {
        host: "127.0.0.1".into(),
        port: dead.port(),
        dns: None,
    });
    assert!(egress_warnings(&Ok(auto), None, false, status.auto_dns).is_empty());

    let control = Control::start(
        pipeline.monitor(),
        None,
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let view = control.sources().unwrap().into_iter().next().unwrap();
    assert_eq!(view.settings.egress, Ok(saved));
    let direct = SourceChange {
        egress: Some(EgressSetting::Direct),
        ..SourceChange::default()
    };
    assert!(matches!(
        control.update_source(id, direct.clone()).await,
        Err(SourceError::PasswordRequired)
    ));
    let view = control
        .update_source(
            id,
            SourceChange {
                password_confirmed: true,
                ..direct
            },
        )
        .await
        .unwrap();
    assert_eq!(view.settings.egress, Ok(EgressSetting::Direct));
    // The plugin declares one agent at most (the strict default).
    assert!(matches!(
        control
            .update_source(
                id,
                SourceChange {
                    agents: Some(2),
                    ..SourceChange::default()
                },
            )
            .await,
        Err(SourceError::Invalid {
            field: "agents",
            ..
        })
    ));
    let view = control
        .update_source(
            id,
            SourceChange {
                schedule: Some(vec![Window::new(60, 420)]),
                agents: Some(1),
                ..SourceChange::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(view.settings.schedule, Some(vec![Window::new(60, 420)]));
    assert_eq!(view.settings.agents, Some(1));
    pipeline.shutdown().await.unwrap();
}

/// An egress setting this build can't read fails closed (runner, #394):
/// the plugin runs with its route down for good, every request is refused,
/// and the view says the setting is unreadable instead of direct. A
/// schedule that can't be read falls back to its default.
#[tokio::test]
async fn an_unreadable_egress_setting_refuses_every_request() {
    use lodestar_pipeline::control::{Unreadable, WARN_SETTING_UNREADABLE, egress_warnings};
    use lodestar_sources::{DownReason, EgressFactory, Endpoint, RouteState, SocksDns};
    use lodestar_store::SourceSetting;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    // A route a later build might add, and a damaged SOCKS5 value.
    let rows = [
        ("newer", "interface wg0"),
        ("damaged", "socks5 10.8.0.1 1080"),
    ];
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    for (plugin, text) in rows {
        let id = store
            .register_source_as(plugin, "1", SourceState::Enabled, 0)
            .unwrap();
        store
            .set_source_settings(
                id,
                &[
                    (SourceSetting::Egress, Some(text)),
                    (SourceSetting::Schedule, Some("not a schedule")),
                ],
            )
            .unwrap();
    }
    drop(store);
    let results: Vec<_> = rows.iter().map(|_| Arc::new(Mutex::new(None))).collect();
    let plugins: Vec<Arc<dyn SourcePlugin>> = rows
        .iter()
        .zip(&results)
        .map(|((id, _), result)| {
            Arc::new(Fetches {
                manifest: Manifest {
                    id,
                    name: id,
                    version: "1",
                    kinds: &[Kind::Discovery],
                    networks: &[Network::Bt],
                    endpoints: &[Endpoint {
                        protocol: "https",
                        host: "feed.example",
                    }],
                    risk: Risk::Low,
                    consent: Consent::None,
                    default_priority: Priority::Normal,
                    enabled_by_default: true,
                    always_adult: false,
                    finds_private: false,
                },
                result: result.clone(),
            }) as Arc<dyn SourcePlugin>
        })
        .collect();
    let config = PipelineConfig {
        egress: Some(EgressFactory::new(Arc::new(
            lodestar_sources::egress::NoCredentials,
        ))),
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(
        config,
        Store::open(&db, StoreConfig::default()).unwrap(),
        plugins,
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    for result in &results {
        until("the plugin's request", || result.lock().unwrap().is_some()).await;
        let got = result.lock().unwrap().take().unwrap();
        assert!(
            matches!(&got, Err(lodestar_sources::HttpError::EgressDown(e)) if e.contains("couldn't be read")),
            "{got:?}"
        );
    }
    for status in pipeline.sources() {
        let live = status.egress.clone().unwrap();
        assert_eq!(
            live.status.state,
            RouteState::Down(DownReason::SettingUnreadable),
            "{}",
            status.plugin
        );
        assert_eq!(live.route, None);
        assert_eq!(live.setting, Err(Unreadable));
        assert_eq!(live.status.counters.kill_switch_refusals, 1);
    }
    let control = Control::start(
        pipeline.monitor(),
        None,
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    for view in control.sources().unwrap() {
        assert_eq!(view.settings.egress, Err(Unreadable));
        assert_eq!(view.settings.schedule, None, "its default applies");
        assert_eq!(view.egress_warnings, [WARN_SETTING_UNREADABLE]);
    }
    assert_eq!(
        egress_warnings(&Err(Unreadable), None, true, SocksDns::Proxy),
        [WARN_SETTING_UNREADABLE]
    );
    pipeline.shutdown().await.unwrap();
}

/// A purge stops its source's plugin at once, survives a crash partway
/// (the source stays off, what was done stays done, and enabling waits
/// for the purge), and finishes when it's run again (SRC-14b).
#[tokio::test]
async fn a_purge_stops_the_source_survives_a_crash_and_finishes_when_run_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let start = |store| async {
        let (p, ran) = probe_with("nyaa", Consent::None, true);
        let pipeline = Pipeline::start_with(
            PipelineConfig::default(),
            store,
            vec![p as Arc<dyn SourcePlugin>],
            Arc::new(NoFetch),
        )
        .await
        .unwrap();
        let control = Control::start(
            pipeline.monitor(),
            None,
            Arc::new(Mutex::new(
                Store::open(&db, StoreConfig::default()).unwrap(),
            )),
            false,
            Intensity::Balanced,
        )
        .await
        .unwrap();
        (pipeline, control, ran)
    };
    let (pipeline, control, ran) = start(Store::open(&db, StoreConfig::default()).unwrap()).await;
    until("the source runs", || ran.load(Ordering::SeqCst)).await;
    let id = pipeline.sources()[0].id;
    {
        let store = control.store();
        let mut store = store.lock().unwrap();
        store
            .update_source_secrets(id, &[("api_key", b"sealed")], &[], None)
            .unwrap();
    }
    // Only with the password.
    assert!(matches!(
        control.begin_purge(id, false).await,
        Err(SourceError::PasswordRequired)
    ));
    assert!(pipeline.sources()[0].running);
    control.begin_purge(id, true).await.unwrap();
    // Its plugin stopped at once, not at the next restart.
    assert!(!pipeline.sources()[0].running);
    // The "crash": nothing more of the purge runs.
    drop(control);
    drop(pipeline.shutdown().await.unwrap());

    let check = Store::open(&db, StoreConfig::default()).unwrap();
    assert_eq!(stored(&db, "nyaa"), SourceState::Disabled);
    assert!(check.source_purge_started("nyaa").unwrap().is_some());
    assert_eq!(
        check.source_secret_names("nyaa").unwrap(),
        ["api_key"],
        "not finished"
    );
    // A deletion the journal holds, dated long before any snapshot.
    let journalled = |s: &Store| -> i64 {
        s.connection()
            .query_row("SELECT count(*) FROM snapshot_deletions", [], |r| r.get(0))
            .unwrap()
    };
    let journal = |s: &Store| {
        s.connection()
            .execute(
                "INSERT INTO snapshot_deletions (hash, at) VALUES (zeroblob(20), 0)",
                [],
            )
            .unwrap();
    };
    journal(&check);
    drop(check);

    // After a restart it stays off, says so, and can't be enabled yet.
    let (pipeline, control, ran) = start(Store::open(&db, StoreConfig::default()).unwrap()).await;
    assert!(!ran.load(Ordering::SeqCst));
    assert!(control.sources().unwrap()[0].purge_pending);
    let enable = SourceChange {
        enabled: Some(true),
        ..SourceChange::default()
    };
    assert!(matches!(
        control.update_source(id, enable.clone()).await,
        Err(SourceError::Invalid {
            field: "enabled",
            ..
        })
    ));
    // Run again, it finishes: everything of the source's is gone.
    control.begin_purge(id, true).await.unwrap();
    let mut cursor = Some(lodestar_store::unverified::PurgeCursor::START);
    while let Some(from) = cursor {
        cursor = control.purge_step(id, from).await.unwrap().next;
    }
    // The writer's own first pass lets the journal go. What comes after it
    // is for the writer's next: the purge's pass leaves it.
    let store = control.store();
    until("the writer's first pass", || {
        journalled(&store.lock().unwrap()) == 0
    })
    .await;
    journal(&store.lock().unwrap());
    control.finish_purge(id).await.unwrap();
    assert_eq!(journalled(&store.lock().unwrap()), 1);
    let view = &control.sources().unwrap()[0];
    assert!(!view.purge_pending);
    assert_eq!(view.state, SourceState::Purged);
    assert!(view.credentials.is_empty());
    // Purged is a fresh, disabled source: it can be enabled again.
    control.update_source(id, enable).await.unwrap();
    drop(control);
    pipeline.shutdown().await.unwrap();
}

/// Takes any settings, and counts the checks that reached it.
struct Settable {
    manifest: Manifest,
    checks: Arc<std::sync::atomic::AtomicUsize>,
}

impl SourcePlugin for Settable {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn config_editable(&self) -> bool {
        true
    }

    fn config_json(&self) -> Option<String> {
        Some("{}".into())
    }

    fn check_config(&self, json: &str) -> Result<String, lodestar_sources::ConfigRefusal> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(json.to_owned())
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// SRC-13c: the control's own size cap holds before the plugin is asked,
/// a plugin whose settings can't be written refuses them, and what's saved
/// is pending until the next start.
#[tokio::test]
async fn settings_are_capped_checked_by_the_plugin_and_pending_until_a_start() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let settable = Arc::new(Settable {
        manifest: Manifest {
            id: "settable",
            ..probe("settable", Consent::None).0.manifest.clone()
        },
        checks: checks.clone(),
    });
    let (plain, _) = probe("plain", Consent::None);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![settable, plain],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let control_store = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let control = Control::start(
        pipeline.monitor(),
        None,
        control_store,
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let id = |plugin: &str| {
        pipeline
            .sources()
            .into_iter()
            .find(|s| s.plugin == plugin)
            .unwrap()
            .id
    };
    let config = |json: String| SourceChange {
        config: Some(json),
        ..SourceChange::default()
    };
    let big = format!(
        "{{\"x\":\"{}\"}}",
        "a".repeat(lodestar_pipeline::control::MAX_CONFIG_BYTES)
    );
    assert!(matches!(
        control.update_source(id("settable"), config(big)).await,
        Err(SourceError::Invalid {
            field: "config",
            ..
        })
    ));
    assert_eq!(
        checks.load(Ordering::SeqCst),
        0,
        "refused before the plugin"
    );
    assert!(matches!(
        control
            .update_source(id("plain"), config("{}".into()))
            .await,
        Err(SourceError::Invalid {
            field: "config",
            ..
        })
    ));
    let view = control
        .update_source(id("settable"), config(r#"{"a":1}"#.into()))
        .await
        .unwrap();
    assert!(view.config_pending, "applies at the next start");
    // The plugin is asked once for the write and once for the view.
    assert!(checks.load(Ordering::SeqCst) >= 1);
    let same = control
        .update_source(id("settable"), config("{}".into()))
        .await
        .unwrap();
    assert!(!same.config_pending, "the running settings, saved again");
    pipeline.shutdown().await.unwrap();
}

/// Sends one "request" (a count) every 10 ms while it runs: the stand-in
/// for a plugin whose lookups go out until it's stopped.
struct Ticker {
    manifest: Manifest,
    sent: Arc<std::sync::atomic::AtomicU64>,
}

impl SourcePlugin for Ticker {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn policy(&self) -> &lodestar_sources::Policy {
        &PROBE_POLICY
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let sent = self.sent.clone();
        Box::pin(async move {
            loop {
                tokio::select! {
                    () = ctx.shutdown.requested() => return Ok(()),
                    () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
                        sent.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        })
    }
}

fn ticker(id: &'static str, consent: Consent) -> (Arc<Ticker>, Arc<std::sync::atomic::AtomicU64>) {
    let sent = Arc::default();
    let (p, _) = probe_with(id, consent, true);
    (
        Arc::new(Ticker {
            manifest: p.manifest.clone(),
            sent: Arc::clone(&sent),
        }),
        sent,
    )
}

async fn started(
    db: &std::path::Path,
    plugin: Arc<dyn SourcePlugin>,
) -> (Pipeline, Control, Arc<Mutex<Store>>) {
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(db, StoreConfig::default()).unwrap(),
        vec![plugin],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let store = Arc::new(Mutex::new(Store::open(db, StoreConfig::default()).unwrap()));
    let control = Control::start(
        pipeline.monitor(),
        None,
        store.clone(),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    (pipeline, control, store)
}

/// Turning a running source off stops its plugin at once, not at the next
/// start (X-tcache-recheck, superseding "applies at the next start" for
/// disabling): once the change returns it has ended, so nothing more goes
/// out. Turning it back on isn't blocked by that stop, and it runs again
/// from the next start, as every enable does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_a_running_source_off_stops_it_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (p, sent) = ticker("nyaa", Consent::None);
    let (pipeline, control, _) = started(&db, p).await;
    until("it sends", || sent.load(Ordering::SeqCst) >= 3).await;
    let id = pipeline.sources()[0].id;
    let off = SourceChange {
        enabled: Some(false),
        ..SourceChange::default()
    };
    let view = control.update_source(id, off).await.unwrap();
    assert_eq!(view.state, SourceState::Disabled);
    // Ended by the time the change returned: its `run` has returned, so
    // nothing more can go out (no wait needed to show it).
    assert!(!pipeline.sources()[0].running, "still running after off");

    // On again: allowed, and it runs from the next start.
    let on = SourceChange {
        enabled: Some(true),
        ..SourceChange::default()
    };
    let view = control.update_source(id, on).await.unwrap();
    assert_eq!(view.state, SourceState::Enabled);
    // It says it was stopped since this start, so the API can show it
    // runs only from the next one.
    assert!(view.stopped && !view.status.running, "{view:?}");
    drop(control);
    pipeline.shutdown().await.unwrap();
    let (p, sent) = ticker("nyaa", Consent::None);
    let (pipeline, _control, _) = started(&db, p).await;
    until("it sends again after the start", || {
        sent.load(Ordering::SeqCst) >= 1
    })
    .await;
    pipeline.shutdown().await.unwrap();
}

/// Removing the credential an enabled Account source needs disables it
/// and stops its running plugin at once (a key read once at start, as
/// Prowlarr's is, isn't used again).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_account_source_that_loses_its_credential_stops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    {
        let (p, _) = ticker("acct", Consent::Account);
        let (pipeline, control, store) = started(&db, p).await;
        let id = pipeline.sources()[0].id;
        let creds =
            SourceCredentials::with_keys(store.clone(), Arc::new(SecretStore::from_key(&[3; 32])));
        control
            .update_credentials(
                id,
                &creds,
                vec![("api_key".into(), Some(Secret::new("the-key-value")))],
            )
            .await
            .unwrap();
        let on = SourceChange {
            enabled: Some(true),
            password_confirmed: true,
            ..SourceChange::default()
        };
        // Everything it needs, but not what the user was shown.
        let r = control.update_source(id, on.clone()).await;
        assert!(
            matches!(&r, Err(SourceError::Invalid { field: "endpoints", reason })
                if reason == lodestar_pipeline::control::NOT_SHOWN_REASON),
            "{r:?}"
        );
        let view = control.sources().unwrap().remove(0);
        assert_eq!(view.state, SourceState::Disabled);
        let on = SourceChange {
            shown: Some(view.addresses),
            ..on
        };
        control.update_source(id, on).await.unwrap();
        drop(control);
        pipeline.shutdown().await.unwrap();
    }
    let (p, sent) = ticker("acct", Consent::Account);
    let (pipeline, control, store) = started(&db, p).await;
    until("it sends", || sent.load(Ordering::SeqCst) >= 1).await;
    let id = pipeline.sources()[0].id;
    let creds = SourceCredentials::with_keys(store, Arc::new(SecretStore::from_key(&[3; 32])));
    let view = control
        .update_credentials(id, &creds, vec![("api_key".into(), None)])
        .await
        .unwrap();
    assert_eq!(view.state, SourceState::Disabled);
    // Ended by the time the change returned, so nothing more can go out.
    assert!(
        !pipeline.sources()[0].running,
        "still running without its key"
    );
    assert_eq!(stored(&db, "acct"), SourceState::Disabled);
    pipeline.shutdown().await.unwrap();
}

/// X-consent-gate-lift-account: a source whose address comes from its
/// settings shows the saved one, which the next start uses, and can't be
/// turned on without one, whatever else is there: its dialog would name
/// nothing its credentials are sent to.
#[tokio::test]
async fn a_source_with_no_saved_address_cant_be_turned_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let manifest = probe("acct", Consent::Account).0.manifest.clone();
    let (pipeline, control, store) = started(&db, Arc::new(Addressed(manifest, true))).await;
    let id = pipeline.sources()[0].id;
    let creds = SourceCredentials::with_keys(store, Arc::new(SecretStore::from_key(&[3; 32])));
    let view = control
        .update_credentials(id, &creds, vec![("api_key".into(), Some(Secret::new("k")))])
        .await
        .unwrap();
    assert!(view.addresses.is_empty(), "{:?}", view.addresses);
    let on = |shown: &[&str], config: Option<&str>| SourceChange {
        enabled: Some(true),
        shown: Some(shown.iter().map(|a| (*a).to_owned()).collect()),
        password_confirmed: true,
        config: config.map(str::to_owned),
        ..SourceChange::default()
    };
    let r = control.update_source(id, on(&[], None)).await;
    assert!(
        matches!(&r, Err(SourceError::Invalid { field: "enabled", reason })
            if reason == lodestar_pipeline::control::NO_ADDRESS_REASON),
        "{r:?}"
    );
    assert_eq!(stored(&db, "acct"), SourceState::Disabled);
    // Sent with the enable counts: it's the first one, so the key stays.
    let view = control
        .update_source(id, on(&[], Some("http://one.lan:9696")))
        .await
        .unwrap();
    assert_eq!(view.addresses, ["http://one.lan:9696"]);
    assert_eq!(view.state, SourceState::Enabled);
    // Another one, sent with an enable: the key was for the first, so
    // nothing is written and it stays off.
    let off = SourceChange {
        enabled: Some(false),
        ..SourceChange::default()
    };
    control.update_source(id, off).await.unwrap();
    let r = control
        .update_source(
            id,
            on(&["http://one.lan:9696"], Some("http://two.lan:9696")),
        )
        .await;
    assert!(matches!(r, Err(SourceError::CredentialsRequired)), "{r:?}");
    let view = control.sources().unwrap().remove(0);
    assert_eq!(view.addresses, ["http://one.lan:9696"]);
    assert_eq!(view.credentials, ["api_key"]);
    assert_eq!(view.state, SourceState::Disabled);
    pipeline.shutdown().await.unwrap();
}

/// Off, on and off again in one run: each change returns, the source ends
/// up off and stopped, and stopping a plugin that's already stopped is
/// harmless.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn off_on_off_leaves_the_source_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (p, sent) = ticker("nyaa", Consent::None);
    let (pipeline, control, _) = started(&db, p).await;
    until("it sends", || sent.load(Ordering::SeqCst) >= 1).await;
    let id = pipeline.sources()[0].id;
    let set = |enabled: bool| SourceChange {
        enabled: Some(enabled),
        ..SourceChange::default()
    };
    for (on, state) in [
        (false, SourceState::Disabled),
        (true, SourceState::Enabled),
        (false, SourceState::Disabled),
    ] {
        let view = control.update_source(id, set(on)).await.unwrap();
        assert_eq!(view.state, state);
        assert!(view.stopped, "{view:?}");
        assert!(!pipeline.sources()[0].running);
    }
    assert_eq!(stored(&db, "nyaa"), SourceState::Disabled);
    pipeline.shutdown().await.unwrap();
}

/// Reads `api_key` and takes any settings; `pins` says whether it keeps
/// the key it was built with (`SourcePlugin::pins_credentials`).
struct Keyed {
    manifest: Manifest,
    pins: bool,
}

const KEYED_POLICY: lodestar_sources::Policy = lodestar_sources::Policy {
    credentials: &[lodestar_sources::consent::CredentialSpec {
        name: "api_key",
        label: "API key",
        kind: lodestar_sources::consent::CredentialKind::Secret,
        required: true,
    }],
    ..lodestar_sources::Policy::STRICT
};

impl SourcePlugin for Keyed {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn policy(&self) -> &lodestar_sources::Policy {
        &KEYED_POLICY
    }

    fn config_editable(&self) -> bool {
        true
    }

    fn config_json(&self) -> Option<String> {
        Some("{}".into())
    }

    fn check_config(&self, json: &str) -> Result<String, lodestar_sources::ConfigRefusal> {
        Ok(json.to_owned())
    }

    fn pins_credentials(&self) -> bool {
        self.pins
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// X-restart-required-creds: a plugin that keeps the key it was built
/// with shows a key saved since as waiting for the next start
/// (`config_pending`, the API's `restart_required`), and the next start
/// clears it. One that reads its key fresh never shows it.
#[tokio::test]
async fn a_pinned_credential_saved_since_the_start_waits_for_a_restart() {
    const PLANTED: &str = "planted-fake-key-0123456789";
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let keys = Arc::new(SecretStore::from_key(&[7; 32]));
    let keyed = |id: &'static str, pins: bool| -> Arc<dyn SourcePlugin> {
        Arc::new(Keyed {
            manifest: Manifest {
                id,
                ..probe(id, Consent::Account).0.manifest.clone()
            },
            pins,
        })
    };
    let start = || async {
        let pipeline = Pipeline::start_with(
            PipelineConfig::default(),
            Store::open(&db, StoreConfig::default()).unwrap(),
            vec![keyed("pinning", true), keyed("fresh", false)],
            Arc::new(NoFetch),
        )
        .await
        .unwrap();
        let store = Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        ));
        let control = Control::start(
            pipeline.monitor(),
            None,
            store.clone(),
            false,
            Intensity::Balanced,
        )
        .await
        .unwrap();
        let creds = SourceCredentials::with_keys(store, keys.clone());
        (pipeline, control, creds)
    };
    let id = |control: &Control, plugin: &str| {
        control
            .sources()
            .unwrap()
            .into_iter()
            .find(|v| v.status.plugin == plugin)
            .unwrap()
            .status
            .id
    };
    let pending = |control: &Control, plugin: &str| {
        let views = control.sources().unwrap();
        assert!(!format!("{views:?}").contains(PLANTED), "{views:?}");
        views
            .into_iter()
            .find(|v| v.status.plugin == plugin)
            .unwrap()
            .config_pending
    };
    let set_key =
        |control: &Control, creds: &SourceCredentials, plugin: &str, key: Option<&str>| {
            let (control, creds, id) = (control.clone(), creds.clone(), id(control, plugin));
            let key = key.map(Secret::new);
            async move {
                let view = control
                    .update_credentials(id, &creds, vec![("api_key".into(), key)])
                    .await
                    .unwrap();
                assert!(!format!("{view:?}").contains(PLANTED), "{view:?}");
                view.config_pending
            }
        };

    // A first key, stored after the start: the pinning plugin waits for
    // the next one; the fresh one reads it at its next run.
    let (pipeline, control, creds) = start().await;
    assert!(!pending(&control, "pinning") && !pending(&control, "fresh"));
    assert!(set_key(&control, &creds, "pinning", Some(PLANTED)).await);
    assert!(!set_key(&control, &creds, "fresh", Some(PLANTED)).await);
    assert!(!pending(&control, "fresh"), "a fresh reader never waits");
    assert!(!format!("{control:?}").contains(PLANTED));
    pipeline.shutdown().await.unwrap();
    drop(control);

    // The next start runs on it: nothing waits.
    let (pipeline, control, creds) = start().await;
    assert!(!pending(&control, "pinning"), "cleared by the restart");
    // A hand-over to the address it already has: the same settings saved
    // again, and a new key. The settings alone don't wait; the key does.
    let view = control
        .update_source(
            id(&control, "pinning"),
            SourceChange {
                config: Some("{}".into()),
                ..SourceChange::default()
            },
        )
        .await
        .unwrap();
    assert!(!view.config_pending, "the running settings, saved again");
    assert!(set_key(&control, &creds, "pinning", Some("companion-key-abc")).await);
    // Back to the start's value: it's another write, sealed afresh, so it
    // still waits, as a revision counter would.
    assert!(set_key(&control, &creds, "pinning", Some(PLANTED)).await);
    pipeline.shutdown().await.unwrap();
    drop(control);

    // Removed since the start: it waits too (it's running on a key it no
    // longer has). The fresh reader still never does. The first write
    // comes before any view is read, so the record is the start's, not
    // taken at the first read.
    let (pipeline, control, creds) = start().await;
    let pinning_id = pipeline
        .sources()
        .into_iter()
        .find(|s| s.plugin == "pinning")
        .unwrap()
        .id;
    let view = control
        .update_credentials(
            pinning_id,
            &creds,
            vec![("api_key".into(), Some(Secret::new(PLANTED)))],
        )
        .await
        .unwrap();
    assert!(view.config_pending, "a write before the first read counts");
    pipeline.shutdown().await.unwrap();
    drop(control);
    let (pipeline, control, creds) = start().await;
    assert!(!pending(&control, "pinning"));
    // Another source's write leaves it alone.
    assert!(!set_key(&control, &creds, "fresh", Some("other-key")).await);
    assert!(
        !pending(&control, "pinning"),
        "only its own credentials count"
    );
    assert!(set_key(&control, &creds, "pinning", None).await);
    assert!(!set_key(&control, &creds, "fresh", None).await);
    pipeline.shutdown().await.unwrap();
    drop(control);

    // Purged since the start: the purge stops it and drops its key with
    // its settings, so nothing waits for a restart.
    let (pipeline, control, creds) = start().await;
    assert!(set_key(&control, &creds, "pinning", Some(PLANTED)).await);
    pipeline.shutdown().await.unwrap();
    drop(control);
    let (pipeline, control, _creds) = start().await;
    let id = id(&control, "pinning");
    assert!(!pending(&control, "pinning"));
    control.begin_purge(id, true).await.unwrap();
    let mut cursor = Some(lodestar_store::unverified::PurgeCursor::START);
    while let Some(from) = cursor {
        cursor = control.purge_step(id, from).await.unwrap().next;
    }
    control.finish_purge(id).await.unwrap();
    let view = control
        .sources()
        .unwrap()
        .into_iter()
        .find(|v| v.status.id == id)
        .unwrap();
    assert!(view.credentials.is_empty(), "the purge dropped its key");
    assert!(!view.config_pending, "a purged source waits for nothing");
    pipeline.shutdown().await.unwrap();
}

/// A purge on a running server takes the purged source's match out of the
/// record without a restart (ENR-G): the step that removed the claim marks
/// its torrent, and re-arms the writer's backfill, whose one pass for the
/// start has already gone past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_purge_on_a_running_server_derives_the_record_again() {
    use lodestar_classify::{AdultKind, ENRICHMENT_VERSION, Record};
    use lodestar_pipeline::enrich::{enrich_with_rule, file_infos};
    use lodestar_store::NewTorrent;
    use lodestar_store::claims::{AdultEnrichment, AdultKind as Pinned, Claims};
    use lodestar_store::unverified::{Network, NewUnverified, PurgeCursor};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let put = |s: &mut Store, name: &str, pin: bool| -> (i64, [u8; 20]) {
        use lodestar_bencode::OwnedValue as V;
        let d = [
            ("length", V::Int(900 << 20)),
            ("name", V::from(name)),
            ("piece length", V::Int(1 << 18)),
            ("pieces", V::Bytes(vec![0; 20 * 3600])),
        ];
        let d = d.into_iter().map(|(k, v)| (k.as_bytes().to_vec(), v));
        let raw = lodestar_bencode::to_vec(&V::Dict(d.collect()));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let dht = s.register_source("dht", "1", 0).unwrap();
        let id = s
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_000,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let mut e = enrich_with_rule(
            name,
            &file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            ),
            Some(true),
        );
        if pin {
            // What the match pinned: a kind the name alone never derives.
            let mut r = Record::decode(&e.data).unwrap();
            assert_ne!(r.adult_kind, Some(AdultKind::Vr));
            r.adult_kind = Some(AdultKind::Vr);
            e.data = r.encode();
        }
        s.set_enrichments(&[(id, e)]).unwrap();
        (id, info.swarm_hashes().next().unwrap().0)
    };
    let (target, enr) = {
        let mut s = Store::open(&db, StoreConfig::default()).unwrap();
        let enr = s.register_source("tpdb", "1", 0).unwrap();
        let (target, key) = put(&mut s, "Garden Party 2021", true);
        let matched = Claims {
            adult: Some(AdultEnrichment {
                kind: Some(Pinned::Vr),
                ..AdultEnrichment::new("3f2c9a1e-0001")
            }),
            ..Claims::default()
        };
        s.put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &key,
            source: enr,
            private_source: false,
            claims: Some(&matched),
            at: 1_700_000_000,
        }])
        .unwrap();
        assert_eq!(s.torrent_claims(target).unwrap().len(), 1);
        // A later torrent for the start's pass to derive: once it's done,
        // that pass is past the target.
        let (sentinel, _) = put(&mut s, "Harbour Walk 2022", false);
        s.mark_unenriched(&[sentinel]).unwrap();
        s.set_source_state(enr, SourceState::Disabled).unwrap();
        (target, enr)
    };
    let config = PipelineConfig {
        flush_every: std::time::Duration::from_millis(100),
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(
        config,
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let control = Control::start(
        pipeline.monitor(),
        None,
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let current = |id: i64| reader.enrichment(id).unwrap().unwrap().version == ENRICHMENT_VERSION;
    // The start's pass has derived every marked torrent.
    until("the start's backfill pass", || {
        reader
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM torrent_parsed WHERE parser_ver != ?1",
                [ENRICHMENT_VERSION],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            == 0
    })
    .await;
    let pinned = |id: i64| {
        let e = reader.enrichment(id).unwrap().unwrap();
        Record::decode(&e.data).unwrap().adult_kind == Some(AdultKind::Vr)
    };
    assert!(
        current(target) && pinned(target),
        "untouched by the start's pass"
    );

    let mut cursor = Some(PurgeCursor::START);
    let mut claims = 0;
    while let Some(from) = cursor {
        let step = control.purge_step(enr, from).await.unwrap();
        claims += step.claims_deleted;
        cursor = step.next;
    }
    assert_eq!(claims, 1);
    until("the record derived again without the match", || {
        current(target) && !pinned(target)
    })
    .await;
    drop(control);
    pipeline.shutdown().await.unwrap();
}

/// A purge of an always-adult source on a running server (X-purge-rederive):
/// a torrent only it made Adult is derived again and stops being Adult,
/// without a restart. What the child-safety core decided stays: a kept
/// torrent's flag mark and a hold the source's adult reading earned are
/// untouched by the purge and by the derivation after it (§20.5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_purge_of_an_always_adult_source_derives_its_torrents_again() {
    use lodestar_classify::{ContentType, ENRICHMENT_VERSION};
    use lodestar_pipeline::enrich::{enrich_with_rule, file_infos};
    use lodestar_store::unverified::{Network as Net, NewUnverified, PurgeCursor};
    use lodestar_store::{Filtered, Held, NewTorrent, WriteBatch, flags};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    // A torrent the DHT found and the always-adult source found too,
    // stored Adult as that source makes it.
    let put = |s: &mut Store, name: &str, adult: lodestar_store::SourceId| -> i64 {
        use lodestar_bencode::OwnedValue as V;
        let d = [
            ("length", V::Int(900 << 20)),
            ("name", V::from(name)),
            ("piece length", V::Int(1 << 18)),
            ("pieces", V::Bytes(vec![0; 20 * 3600])),
        ];
        let d = d.into_iter().map(|(k, v)| (k.as_bytes().to_vec(), v));
        let raw = lodestar_bencode::to_vec(&V::Dict(d.collect()));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let dht = s.register_source("dht", "1", 0).unwrap();
        let id = s
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_000,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let key = info.swarm_hashes().next().unwrap().0;
        s.put_unverified(&[NewUnverified {
            network: Net::Bt,
            key: &key,
            source: adult,
            private_source: false,
            claims: None,
            at: 1_700_000_000,
        }])
        .unwrap();
        let e = enrich_with_rule(
            name,
            &file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            ),
            Some(true),
        );
        s.set_enrichments(&[(id, e)]).unwrap();
        id
    };
    let held_hash = [7u8; 20];
    let (target, flagged, adult) = {
        let mut s = Store::open(&db, StoreConfig::default()).unwrap();
        let adult = s.register_source("sukebei", "1", 0).unwrap();
        let target = put(&mut s, "Garden Party 2021", adult);
        let flagged = put(&mut s, "Lake Walk 2020", adult);
        s.connection()
            .execute(
                "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
                [flagged, flags::FLAGGED],
            )
            .unwrap();
        // The rule that gives the mark, so the stored torrents' re-judge
        // (§20.3) gives it again.
        s.add_rule("lake", lodestar_filter::Action::Flag.code(), None, None)
            .unwrap();
        // An item only the source found, held by the Adult-only core
        // while the source made it adult.
        s.put_unverified(&[NewUnverified {
            network: Net::Bt,
            key: &held_hash,
            source: adult,
            private_source: false,
            claims: None,
            at: 1_700_000_000,
        }])
        .unwrap();
        s.write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[held_hash],
                rule: "CS-5a",
                action: 0,
                held: Some(Held::Quarantine),
                sealed: None,
                evidence: &[],
                at: 1_700_000_000,
                expires_at: i64::MAX,
                adult_hold: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
        s.set_source_state(adult, SourceState::Disabled).unwrap();
        (target, flagged, adult)
    };
    let manifest = Manifest {
        id: "sukebei",
        name: "sukebei",
        version: "1",
        kinds: &[Kind::Discovery],
        networks: &[Network::Bt],
        endpoints: &[],
        risk: Risk::High,
        consent: Consent::None,
        default_priority: Priority::Low,
        enabled_by_default: false,
        always_adult: true,
        finds_private: false,
    };
    let ran = Arc::new(AtomicBool::new(false));
    let plugin = Arc::new(Probe {
        manifest,
        ran: ran.clone(),
    });
    let config = PipelineConfig {
        flush_every: std::time::Duration::from_millis(100),
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(
        config,
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![plugin as Arc<dyn SourcePlugin>],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    assert_eq!(pipeline.sources()[0].id, adult);
    let control = Control::start(
        pipeline.monitor(),
        None,
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let is_adult = |id: i64| reader.content_type(id).unwrap() == Some(ContentType::Adult.code());
    let current = |id: i64| reader.enrichment(id).unwrap().unwrap().version == ENRICHMENT_VERSION;
    // Stored Adult while the source is still a finder.
    assert!(is_adult(target) && is_adult(flagged));

    let mut cursor = Some(PurgeCursor::START);
    let mut kept = 0;
    while let Some(from) = cursor {
        let step = control.purge_step(adult, from).await.unwrap();
        kept += step.torrents_kept;
        cursor = step.next;
    }
    assert_eq!(kept, 2);
    until("both derived again without the source", || {
        current(target) && current(flagged) && !is_adult(target) && !is_adult(flagged)
    })
    .await;
    let flags_of = |id: i64| -> i64 {
        reader
            .connection()
            .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_ne!(
        flags_of(flagged) & flags::FLAGGED,
        0,
        "the rule's mark stays"
    );
    // The source's item is gone with it; its hold stays, as adult.
    assert!(reader.unverified(Net::Bt, &held_hash).unwrap().is_none());
    assert_eq!(reader.held_among(&[held_hash]).unwrap(), [true]);
    assert_eq!(
        reader.quarantine_rule(&held_hash).unwrap().as_deref(),
        Some("CS-5a+adult")
    );
    assert!(reader.adult_hold(&held_hash).unwrap());
    assert!(!ran.load(Ordering::SeqCst), "disabled: never ran");
    drop(control);
    pipeline.shutdown().await.unwrap();
}

/// Each source's view carries the BitTorrent unverified items it holds,
/// and a source with none reads 0.
#[tokio::test]
async fn a_sources_view_counts_its_unverified_items() {
    use lodestar_store::unverified::{Network as Tier, NewUnverified};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let a = store
        .register_source_as("probe-a", "1", SourceState::Enabled, 0)
        .unwrap();
    let b = store
        .register_source_as("probe-b", "1", SourceState::Enabled, 0)
        .unwrap();
    let claims = lodestar_store::claims::Claims {
        name: Some("x".into()),
        ..Default::default()
    };
    let item = |key: &'static [u8; 20]| NewUnverified {
        network: Tier::Bt,
        key,
        source: a,
        private_source: false,
        claims: Some(&claims),
        at: 1,
    };
    store
        .put_unverified(&[item(&[1; 20]), item(&[2; 20])])
        .unwrap();
    drop(store);
    let (pa, _) = probe("probe-a", Consent::None);
    let (pb, _) = probe("probe-b", Consent::None);
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open(&db, StoreConfig::default()).unwrap(),
        vec![pa, pb],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let control = Control::start(
        pipeline.monitor(),
        None,
        Arc::new(Mutex::new(
            Store::open(&db, StoreConfig::default()).unwrap(),
        )),
        false,
        Intensity::Balanced,
    )
    .await
    .unwrap();
    let views = control.sources().unwrap();
    let count = |id| views.iter().find(|v| v.status.id == id).unwrap().unverified;
    assert_eq!(count(a), 2);
    assert_eq!(count(b), 0);
    pipeline.shutdown().await.unwrap();
}

/// A source with no state row reads as off, and switching it on or off
/// is refused as unknown, with nothing written: only a stored state can
/// turn a source on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_state_cases() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (p, ran) = probe("nyaa", Consent::None);
    let (pipeline, control, store) = started(&db, p).await;
    let id = pipeline.sources()[0].id;
    store
        .lock()
        .unwrap()
        .connection()
        .execute("DELETE FROM sources WHERE id = ?1", [id.get()])
        .unwrap();

    let view = control
        .sources()
        .unwrap()
        .into_iter()
        .find(|v| v.status.id == id)
        .unwrap();
    assert_eq!(view.state, SourceState::Disabled);
    for enabled in [true, false] {
        let change = SourceChange {
            enabled: Some(enabled),
            ..SourceChange::default()
        };
        let got = control.update_source(id, change).await;
        assert!(matches!(got, Err(SourceError::Unknown)), "{got:?}");
    }
    let rows = store.lock().unwrap().sources().unwrap();
    assert!(rows.iter().all(|r| r.id != id), "a row was written");
    assert!(!ran.load(Ordering::SeqCst), "it ran");
    pipeline.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------
// A saved credential goes only where it was saved for.
// ---------------------------------------------------------------------

fn route_to(route: lodestar_pipeline::control::EgressSetting) -> SourceChange {
    SourceChange {
        egress: Some(route),
        password_confirmed: true,
        ..SourceChange::default()
    }
}

fn proxy_login() -> Vec<(String, Option<Secret>)> {
    vec![
        (
            consent::SOCKS5_USERNAME.into(),
            Some(Secret::new("proxy-user")),
        ),
        (
            consent::SOCKS5_PASSWORD.into(),
            Some(Secret::new("proxy-pass")),
        ),
    ]
}

const PROXY_NAMES: [&str; 2] = [consent::SOCKS5_PASSWORD, consent::SOCKS5_USERNAME];

/// Which changes of route keep the proxy's login, and that a change that
/// stops half-way (a crash, a full disk) leaves the old route with its
/// login.
#[tokio::test]
async fn a_route_change_keeps_or_removes_the_proxy_login() {
    use lodestar_pipeline::control::EgressSetting;
    use lodestar_sources::{ProxySpec, SocksDns};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (feed, _) = probe_with("feed", Consent::None, true);
    let (pipeline, control, store) = started(&db, feed).await;
    let creds = SourceCredentials::with_keys(store, Arc::new(SecretStore::from_key(&[3; 32])));
    let id = pipeline.sources()[0].id;
    let to = |host: &str, port, dns| {
        EgressSetting::Socks5(ProxySpec {
            host: host.into(),
            port,
            dns,
        })
    };
    let first = || to("vpn.example", 1080, None);
    for (saved, new, keeps) in [
        (None, first(), true),
        (Some(EgressSetting::Direct), first(), true),
        (Some(first()), first(), true),
        (
            Some(first()),
            to("vpn.example", 1080, Some(SocksDns::Proxy)),
            true,
        ),
        (Some(first()), to("VPN.example", 1080, None), true),
        (Some(first()), to("vpn.example", 1081, None), false),
        (Some(first()), to("other.example", 1080, None), false),
        (Some(first()), EgressSetting::Direct, false),
    ] {
        {
            let store = control.store();
            let mut store = store.lock().unwrap();
            let text = saved.as_ref().map(EgressSetting::encode);
            store
                .set_source_settings(
                    id,
                    &[(lodestar_store::SourceSetting::Egress, text.as_deref())],
                )
                .unwrap();
        }
        control
            .update_credentials(id, &creds, proxy_login())
            .await
            .unwrap();
        let view = control
            .update_source(id, route_to(new.clone()))
            .await
            .unwrap();
        let (left, gone): (&[&str], &[&str]) = if keeps {
            (&PROXY_NAMES, &[])
        } else {
            (&[], &PROXY_NAMES)
        };
        assert_eq!(view.credentials, left, "{saved:?} {new:?}");
        assert_eq!(view.credentials_removed, gone, "{saved:?} {new:?}");
        // The route isn't its class's, so it stays on; and only that answer
        // names what went.
        assert_eq!(view.state, SourceState::Enabled);
        assert!(control.sources().unwrap()[0].credentials_removed.is_empty());
    }
    let set = |text: &str| {
        let store = control.store();
        let mut store = store.lock().unwrap();
        store
            .set_source_settings(id, &[(lodestar_store::SourceSetting::Egress, Some(text))])
            .unwrap();
    };
    // A route that can't be read: whose login it was isn't known.
    set("interface wg0");
    control
        .update_credentials(id, &creds, proxy_login())
        .await
        .unwrap();
    let view = control.update_source(id, route_to(first())).await.unwrap();
    assert_eq!(view.credentials_removed, PROXY_NAMES);
    // Stopped after the route is written: neither change lands.
    control
        .update_credentials(id, &creds, proxy_login())
        .await
        .unwrap();
    control
        .store()
        .lock()
        .unwrap()
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE DELETE ON main.settings \
             BEGIN SELECT RAISE(ABORT, 'stopped'); END;",
        )
        .unwrap();
    let r = control
        .update_source(id, route_to(to("other.example", 1080, None)))
        .await;
    assert!(matches!(r, Err(SourceError::Store(_))), "{r:?}");
    let view = control.sources().unwrap().remove(0);
    assert_eq!(view.settings.egress, Ok(first()));
    assert_eq!(view.credentials, PROXY_NAMES);
    pipeline.shutdown().await.unwrap();
}

/// A source whose settings name its address, as Prowlarr's do: they're the
/// address itself, and "?" is one its plugin can't read. `false`: a plugin
/// that doesn't say which address its settings name.
struct Addressed(Manifest, bool);

impl SourcePlugin for Addressed {
    fn manifest(&self) -> &Manifest {
        &self.0
    }

    fn policy(&self) -> &lodestar_sources::Policy {
        &PROBE_POLICY
    }

    fn config_editable(&self) -> bool {
        true
    }

    fn check_config(&self, json: &str) -> Result<String, lodestar_sources::ConfigRefusal> {
        Ok(json.to_owned())
    }

    fn saved_addresses(&self, config: Option<&str>) -> Option<Vec<String>> {
        // What follows a space isn't the address.
        let address = config.and_then(|c| c.split(' ').next());
        let address = address.filter(|a| *a != "?");
        self.1
            .then(|| address.into_iter().map(str::to_owned).collect())
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// The credentials a source declares go only to the address its settings
/// named: another address removes them, which turns an Account source off
/// and stops it at once. The proxy's login isn't one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_address_removes_the_credentials_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let manifest = probe("acct", Consent::Account).0.manifest.clone();
    let (pipeline, control, store) = started(&db, Arc::new(Addressed(manifest, true))).await;
    let id = pipeline.sources()[0].id;
    let creds =
        SourceCredentials::with_keys(store.clone(), Arc::new(SecretStore::from_key(&[3; 32])));
    let save = |config: &str| SourceChange {
        config: Some(config.to_owned()),
        password_confirmed: true,
        ..SourceChange::default()
    };
    let mut all = proxy_login();
    all.push(("api_key".into(), Some(Secret::new("the-key"))));
    all.push(("k0".into(), Some(Secret::new("another"))));
    // The key first, then the first address: it stays, also when anything
    // but the address changes.
    control.update_credentials(id, &creds, all).await.unwrap();
    for config in ["http://one.lan", "http://one.lan agents=3"] {
        let view = control.update_source(id, save(config)).await.unwrap();
        assert_eq!(view.credentials.len(), 4, "{config}");
        assert!(view.credentials_removed.is_empty(), "{config}");
    }
    // Turned on in the store, whatever this build's consent gate says.
    store.lock().unwrap().enable_source(id, None).unwrap();
    let view = control
        .update_source(id, save("http://two.lan"))
        .await
        .unwrap();
    assert_eq!(view.credentials_removed, ["api_key", "k0"]);
    assert_eq!(view.credentials, PROXY_NAMES);
    assert_eq!(view.state, SourceState::Disabled);
    assert!(view.stopped);
    // Turning it on in the same change doesn't get past it either.
    let r = control
        .update_source(
            id,
            SourceChange {
                enabled: Some(true),
                ..save("http://three.lan")
            },
        )
        .await;
    assert!(r.is_err(), "{r:?}");
    assert_eq!(stored(&db, "acct"), SourceState::Disabled);
    // Nor with a key saved for the address before: the change is refused
    // whole, so the address and its key stay as they were.
    let both = |k: &str| (k.to_owned(), Some(Secret::new("the-key")));
    let keys = KEYS.map(both).to_vec();
    control.update_credentials(id, &creds, keys).await.unwrap();
    let on = |config: &str| SourceChange {
        enabled: Some(true),
        shown: Some(vec!["http://two.lan".to_owned()]),
        ..save(config)
    };
    let r = control.update_source(id, on("http://three.lan")).await;
    assert!(matches!(r, Err(SourceError::CredentialsRequired)), "{r:?}");
    let view = control.sources().unwrap().remove(0);
    assert_eq!(view.addresses, ["http://two.lan"]);
    assert_eq!(view.credentials.len(), 4);
    assert_eq!(view.state, SourceState::Disabled);
    // With the address unchanged, the same change turns it on.
    let view = control
        .update_source(id, on("http://two.lan"))
        .await
        .unwrap();
    assert_eq!(view.state, SourceState::Enabled);
    let off = SourceChange {
        enabled: Some(false),
        ..SourceChange::default()
    };
    control.update_source(id, off).await.unwrap();
    // One who was shown another address, or none: neither a credential nor
    // the enable is taken.
    for shown in [vec!["http://one.lan".to_owned()], vec![]] {
        let change = SourceChange {
            shown: Some(shown.clone()),
            ..on("http://two.lan")
        };
        let r = control.update_source(id, change).await;
        assert!(matches!(r, Err(SourceError::AddressesChanged)), "{r:?}");
        let other = vec![("k0".into(), None)];
        let r = control
            .update_credentials_shown(id, &creds, other, Some(shown))
            .await;
        assert!(matches!(r, Err(SourceError::AddressesChanged)), "{r:?}");
        let view = control.sources().unwrap().remove(0);
        assert_eq!(view.credentials.len(), 4);
        assert_eq!(view.state, SourceState::Disabled);
    }
    let now = SourceChange {
        enabled: Some(true),
        password_confirmed: true,
        shown: Some(vec!["http://two.lan".to_owned()]),
        ..SourceChange::default()
    };
    let view = control.update_source(id, now).await.unwrap();
    assert_eq!(view.state, SourceState::Enabled);
    let off = SourceChange {
        enabled: Some(false),
        ..SourceChange::default()
    };
    control.update_source(id, off).await.unwrap();
    // Saved settings that name no address: whose key it is isn't known.
    store
        .lock()
        .unwrap()
        .set_source_settings(id, &[(lodestar_store::SourceSetting::Config, Some("?"))])
        .unwrap();
    let key = vec![("api_key".into(), Some(Secret::new("the-key")))];
    control.update_credentials(id, &creds, key).await.unwrap();
    let view = control
        .update_source(id, save("http://two.lan"))
        .await
        .unwrap();
    assert_eq!(view.credentials_removed, ["api_key", "k0"]);
    pipeline.shutdown().await.unwrap();
}

const KEYS: [&str; 2] = ["api_key", "k0"];

/// An Account source `plugin` whose settings name its address (`says`: and
/// that says so), with its keys and a proxy login saved, on. (Turned on in
/// the store, whatever this build's consent gate says.)
async fn addressed(
    dir: &tempfile::TempDir,
    plugin: &'static str,
    says: bool,
) -> (Pipeline, Control, SourceCredentials) {
    let manifest = probe(plugin, Consent::Account).0.manifest.clone();
    let db = dir.path().join("t.db");
    let (pipeline, control, store) = started(&db, Arc::new(Addressed(manifest, says))).await;
    let creds = SourceCredentials::with_keys(store, Arc::new(SecretStore::from_key(&[3; 32])));
    all_saved(&pipeline, &control, &creds).await;
    (pipeline, control, creds)
}

/// Saves both keys and the proxy login, and turns the source on.
async fn all_saved(pipeline: &Pipeline, control: &Control, creds: &SourceCredentials) {
    let id = pipeline.sources()[0].id;
    let mut all = proxy_login();
    all.extend(KEYS.map(|k| (k.to_owned(), Some(Secret::new("the-key")))));
    control.update_credentials(id, creds, all).await.unwrap();
    let store = control.store();
    store.lock().unwrap().enable_source(id, None).unwrap();
}

fn save_config(config: &str) -> SourceChange {
    SourceChange {
        config: Some(config.to_owned()),
        password_confirmed: true,
        ..SourceChange::default()
    }
}

fn set_saved(
    control: &Control,
    id: lodestar_store::SourceId,
    key: lodestar_store::SourceSetting,
    text: Option<&str>,
) {
    let store = control.store();
    let mut store = store.lock().unwrap();
    store.set_source_settings(id, &[(key, text)]).unwrap();
}

/// A plugin that doesn't say which address its settings name: any change
/// of them removes its credentials, and only a change does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_whose_address_isnt_said_count_as_another() {
    let dir = tempfile::tempdir().unwrap();
    let (pipeline, control, _) = addressed(&dir, "acct", false).await;
    let id = pipeline.sources()[0].id;
    for same in ["https://one.lan", "https://one.lan"] {
        let view = control.update_source(id, save_config(same)).await.unwrap();
        assert!(view.credentials_removed.is_empty());
        assert_eq!(view.state, SourceState::Enabled);
    }
    let change = save_config("https://one.lan agents=3");
    let view = control.update_source(id, change).await.unwrap();
    assert_eq!(view.credentials_removed, KEYS);
    assert_eq!(view.state, SourceState::Disabled);
    pipeline.shutdown().await.unwrap();
}

/// Another proxy, one more or one less removes the credentials of a source
/// whose address isn't `https`, or can't be told, which turns it off. An
/// `https` one keeps them, and so does the same proxy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_proxy_removes_the_credentials_unless_the_address_is_https() {
    use lodestar_pipeline::control::EgressSetting;
    use lodestar_sources::{ProxySpec, SocksDns};
    use lodestar_store::SourceSetting::{Config, Egress};
    let to = |host: &str, dns| {
        EgressSetting::Socks5(ProxySpec {
            host: host.into(),
            port: 1080,
            dns,
        })
    };
    let (a, b) = (to("a.example", None), to("b.example", None));
    let direct = EgressSetting::Direct;
    let by_name = to("A.example", Some(SocksDns::Proxy));
    for says in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (pipeline, control, creds) = addressed(&dir, "acct", says).await;
        let id = pipeline.sources()[0].id;
        for (config, clear) in [
            (Some("http://one.lan"), true),
            (Some("https://one.lan"), !says),
            (Some("?"), true),
            (None, !says),
        ] {
            for (saved, new, moves) in [
                (None, &direct, false),
                (None, &a, true),
                // Off, and on again.
                (Some(a.encode()), &direct, true),
                (Some(direct.encode()), &a, true),
                (Some(a.encode()), &a, false),
                (Some(a.encode()), &by_name, false),
                (Some(a.encode()), &b, true),
                (Some("interface wg0".to_owned()), &direct, true),
            ] {
                set_saved(&control, id, Config, config);
                set_saved(&control, id, Egress, saved.as_deref());
                all_saved(&pipeline, &control, &creds).await;
                let view = control
                    .update_source(id, route_to(new.clone()))
                    .await
                    .unwrap();
                let case = format!("says={says} {config:?} {saved:?} {new:?}");
                let gone = clear && moves;
                for key in KEYS {
                    let has = |v: &[String]| v.iter().any(|n| n == key);
                    assert_eq!(has(&view.credentials_removed), gone, "{case}");
                    assert_eq!(has(&view.credentials), !gone, "{case}");
                }
                let state = match gone {
                    true => SourceState::Disabled,
                    false => SourceState::Enabled,
                };
                assert_eq!(view.state, state, "{case}");
            }
        }
        pipeline.shutdown().await.unwrap();
    }
}

/// A source whose settings can't be written: the addresses in its manifest
/// say whether another proxy could read its credentials.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_proxy_goes_by_the_manifest_without_settings() {
    use lodestar_sources::{Endpoint, ProxySpec};
    const HTTPS: Endpoint = Endpoint {
        protocol: "https",
        host: "one.example",
    };
    const HTTP: Endpoint = Endpoint {
        protocol: "http",
        host: "api.one.example:9001",
    };
    for (endpoints, gone) in [(&[HTTPS][..], false), (&[HTTPS, HTTP][..], true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = probe("acct", Consent::Account).0.manifest.clone();
        manifest.endpoints = endpoints;
        let plugin = Arc::new(Probe {
            manifest,
            ran: Arc::new(AtomicBool::new(false)),
        });
        let (pipeline, control, store) = started(&dir.path().join("t.db"), plugin).await;
        let creds = SourceCredentials::with_keys(store, Arc::new(SecretStore::from_key(&[3; 32])));
        all_saved(&pipeline, &control, &creds).await;
        let proxy = lodestar_pipeline::control::EgressSetting::Socks5(ProxySpec {
            host: "a.example".into(),
            port: 1080,
            dns: None,
        });
        let id = pipeline.sources()[0].id;
        let view = control.update_source(id, route_to(proxy)).await.unwrap();
        let want: &[&str] = if gone { &KEYS } else { &[] };
        assert_eq!(view.credentials_removed, want, "{endpoints:?}");
        pipeline.shutdown().await.unwrap();
    }
}

/// A hand-over to another address removes the other credentials the source
/// declares; one to the same address leaves them. The proxy's login stays
/// either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hand_over_to_another_address_removes_the_other_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let (pipeline, control, creds) = addressed(&dir, "acct", true).await;
    let id = pipeline.sources()[0].id;
    let mut before = None;
    for (config, left) in [
        ("http://one.lan", 4),
        ("http://one.lan agents=3", 4),
        ("http://two.lan", 3),
    ] {
        let key = ("api_key", Secret::new(config));
        let row = ("companions.test.handed", config.to_owned());
        let done = control
            .hand_over_source(id, &creds, before.clone(), config.to_owned(), key, row)
            .await;
        assert!(matches!(done, Ok(true)), "{config}: {done:?}");
        let view = control.sources().unwrap().remove(0);
        assert_eq!(view.credentials.len(), left, "{config}");
        assert_eq!(view.credentials.iter().any(|n| n == "k0"), left == 4);
        let saved = creds.get("acct", "api_key").unwrap().unwrap();
        assert_eq!(saved.expose(), config);
        before = Some(config.to_owned());
    }
    pipeline.shutdown().await.unwrap();
}

/// The source changes logged in this test binary, each as its whole line.
struct Lines(Mutex<Vec<String>>);

impl lodestar_log::Sink for Lines {
    fn record(&self, r: &lodestar_log::Record<'_>) {
        if r.event.id == lodestar_pipeline::log_events::SOURCE_STATE_CHANGED::EVENT.id {
            let line = r.text(lodestar_log::Mask::NONE, None);
            self.0.lock().unwrap().push(line);
        }
    }
}

/// The log says why a source went off with its credentials, and gives no
/// reason when you turn it off. (Other tests log too: only this one uses
/// its plugin's id.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_log_says_the_credentials_were_removed() {
    static LINES: Lines = Lines(Mutex::new(Vec::new()));
    lodestar_log::set_sink(&LINES).expect("the only sink in this test binary");
    lodestar_pipeline::log_events::SOURCE_STATE_CHANGED::EVENT.set_on(true);
    let dir = tempfile::tempdir().unwrap();
    let (pipeline, control, creds) = addressed(&dir, "logged-acct", true).await;
    let id = pipeline.sources()[0].id;
    let reasons = || -> Vec<bool> {
        let lines = LINES.0.lock().unwrap();
        let mine = lines.iter().filter(|l| l.contains("logged-acct"));
        mine.map(|l| l.contains("credentials_removed")).collect()
    };
    for config in ["http://one.lan", "http://two.lan"] {
        control
            .update_source(id, save_config(config))
            .await
            .unwrap();
    }
    assert_eq!(reasons(), [true]);
    all_saved(&pipeline, &control, &creds).await;
    let off = SourceChange {
        enabled: Some(false),
        ..SourceChange::default()
    };
    control.update_source(id, off).await.unwrap();
    assert_eq!(reasons(), [true, false]);
    pipeline.shutdown().await.unwrap();
}
