use std::sync::{Arc, Mutex};

use lodestar_api::settings::ListenerRefusal;
use lodestar_companions::loopback::{Account, Approved, Holder, Listener, Listening, Program};
use lodestar_store::{Store, StoreConfig};

use super::{Listeners, ROW_PREFIX};

const OWN: u32 = 7;
const CONSOLE: u32 = 1;

fn store(dir: &tempfile::TempDir) -> Arc<Mutex<Store>> {
    Arc::new(Mutex::new(
        Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap(),
    ))
}

/// Who listens, as the listeners are told: whatever `holder` holds at the
/// read, bound to every address.
type Holding = Arc<Mutex<Option<Holder>>>;

fn held(h: Option<Holder>) -> Holding {
    Arc::new(Mutex::new(h))
}

fn account(uid: u32) -> Option<Holder> {
    Some(Holder {
        bound: "::".parse().unwrap(),
        account: Some(Account::Uid(uid)),
        program: None,
        kin: lodestar_companions::loopback::Kin::Apart,
    })
}

fn program(pid: u32) -> Option<Holder> {
    Some(Holder {
        bound: "::".parse().unwrap(),
        account: None,
        program: Some(Program {
            path: r"C:\ProgramData\Prowlarr\bin\Prowlarr.exe".into(),
            pid,
            created: 7,
            session: CONSOLE,
        }),
        kin: lodestar_companions::loopback::Kin::Apart,
    })
}

/// Listeners over `approved` and `store`, told `holding`; this computer's
/// other address is 192.168.1.5, and `media.lan` names it.
fn listeners(approved: Arc<Approved>, store: Arc<Mutex<Store>>, holding: Holding) -> Listeners {
    Listeners::new(approved, store).reading(
        move |_| {
            Some(Listening {
                own: Account::Uid(OWN),
                holders: holding.lock().unwrap().clone().into_iter().collect(),
                console: Some(CONSOLE),
            })
        },
        || Some(vec!["192.168.1.5".parse().unwrap()]),
        |host, _| match host {
            "media.lan" => vec!["192.168.1.5".parse().unwrap()],
            "far.example" => vec!["93.184.215.14".parse().unwrap()],
            _ => Vec::new(),
        },
    )
}

fn rows(store: &Arc<Mutex<Store>>) -> Vec<(String, String)> {
    store
        .lock()
        .unwrap()
        .settings_with_prefix(ROW_PREFIX)
        .unwrap()
}

#[test]
fn an_approved_account_is_in_force_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    for url in [
        "http://127.0.0.1:8080/",
        "http://media.lan:8080",
        "http://[::1]:8080/x",
        "http://[::ffff:127.0.0.1]:8080/",
    ] {
        let named = l.named(url).unwrap_or_else(|| panic!("{url}"));
        assert_eq!((named.port, named.kind.as_str()), (8080, "account"));
    }
    // Not on this computer: nothing to name.
    assert_eq!(l.named("http://far.example:8080/"), None);
    assert_eq!(l.named("http://192.168.1.6:8080/"), None);
    let id = Listener::Account(Account::Uid(1001)).id();
    let got = l.approve(8080, &id).unwrap();
    assert_eq!(got.id, id);
    assert_eq!(
        approved.get(8080),
        Some(Listener::Account(Account::Uid(1001)))
    );
    assert_eq!(l.list(), vec![got.clone()]);
    assert_eq!(rows(&db).len(), 1);
    // At the next start, for a port a saved client names.
    let fresh = Arc::new(Approved::new());
    listeners(fresh.clone(), db.clone(), held(None)).restore(&[8080, 9696]);
    assert_eq!(fresh.get(8080), Some(Listener::Account(Account::Uid(1001))));
}

#[test]
fn a_program_approval_holds_for_that_run_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let holding = held(program(40));
    let l = listeners(approved.clone(), db.clone(), holding.clone());
    let named = l.named("http://127.0.0.1:9696/").unwrap();
    assert_eq!(named.kind, "program");
    assert_eq!(named.pid, Some(40));
    let got = l.approve(9696, &named.id).unwrap();
    assert_eq!(got.id, named.id);
    // Not kept: no row, and nothing at the next start.
    assert!(rows(&db).is_empty());
    let fresh = Arc::new(Approved::new());
    listeners(fresh.clone(), db.clone(), held(None)).restore(&[9696]);
    assert_eq!(fresh.get(9696), None);
    // Another run of the program is another listener: the approval of
    // the first doesn't approve it.
    *holding.lock().unwrap() = program(41);
    let again = l.named("http://127.0.0.1:9696/").unwrap();
    assert_eq!(again.pid, Some(41));
    assert_eq!(l.approve(9696, &named.id), Err(ListenerRefusal::Changed));
}

#[test]
fn approvals_are_read_back_only_for_saved_ports() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved, db.clone(), held(account(1001)));
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &Listener::Account(Account::Uid(1001)).id())
        .unwrap();
    let fresh = Arc::new(Approved::new());
    listeners(fresh.clone(), db.clone(), held(None)).restore(&[9696]);
    assert_eq!(fresh.get(8080), None);
    // Set aside for good.
    assert!(rows(&db).is_empty());
}

#[test]
fn a_new_address_or_delete_takes_the_approval_back() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    let id = Listener::Account(Account::Uid(1001)).id();
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &id).unwrap();
    // A saved client names it: kept.
    l.sweep(&[8080]);
    assert!(approved.get(8080).is_some());
    // No saved client names it: taken back, row and all.
    l.sweep(&[9090]);
    assert_eq!(approved.get(8080), None);
    assert!(rows(&db).is_empty() && l.list().is_empty());
    // On request.
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &id).unwrap();
    assert!(l.remove(8080));
    assert!(!l.remove(8080));
    assert_eq!(approved.get(8080), None);
    // One the guided path made for a port is its own.
    let guided = Listener::Account(Account::Uid(1002));
    approved.set(8080, guided.clone());
    l.sweep(&[]);
    assert!(!l.remove(8080));
    assert_eq!(approved.get(8080), Some(guided));
}

#[test]
fn a_different_listener_is_not_approved_by_its_port() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let holding = held(account(1001));
    let l = listeners(approved.clone(), db, holding.clone());
    let first = Listener::Account(Account::Uid(1001)).id();
    // No test named the port.
    assert_eq!(l.approve(8080, &first), Err(ListenerRefusal::NotNamed));
    l.named("http://127.0.0.1:8080/").unwrap();
    // Another listener there at the second read.
    *holding.lock().unwrap() = account(1002);
    assert_eq!(l.approve(8080, &first), Err(ListenerRefusal::Changed));
    // One that can't be told.
    *holding.lock().unwrap() = Some(Holder {
        bound: "::".parse().unwrap(),
        account: None,
        program: None,
        kin: lodestar_companions::loopback::Kin::Apart,
    });
    assert_eq!(l.approve(8080, &first), Err(ListenerRefusal::Unverified));
    assert_eq!(l.named("http://127.0.0.1:8080/"), None);
    // Lodestar's own: nothing to approve.
    *holding.lock().unwrap() = account(OWN);
    assert_eq!(l.approve(8080, &first), Err(ListenerRefusal::Changed));
    assert_eq!(approved.get(8080), None);
    // A listener id of the wrong form.
    *holding.lock().unwrap() = account(1001);
    assert_eq!(l.approve(8080, "not-an-id"), Err(ListenerRefusal::BadId));
}

/// Through the registry, as serve attaches it: kept approvals come back for
/// the ports the saved integrations name, and a save that leaves a port
/// unnamed takes its approval back.
#[tokio::test]
async fn the_registry_keeps_approvals_for_saved_ports_alone() {
    use lodestar_api::settings::SettingsApi;
    let dir = tempfile::tempdir().unwrap();
    let config = super::super::tests::config(dir.path(), None, &[]);
    let r = super::super::tests::registry(dir.path(), &config);
    let save = |url: &str| {
        r.patch(
            "integrations",
            super::super::tests::patch(serde_json::json!({
                "clients": [{ "id": "home", "name": "Home", "kind": "transmission", "url": url }],
                "default_client": "home",
            })),
        )
        .unwrap();
    };
    save("http://127.0.0.1:8080/");
    // A kept approval for the saved port, and one for another.
    let row = |uid: u32, port: u16| {
        lodestar_companions::guided::StoredListener::of(port, &Listener::Account(Account::Uid(uid)))
            .to_row()
    };
    r.store
        .lock()
        .unwrap()
        .set_settings_text(&[
            (&format!("{ROW_PREFIX}8080"), &row(1001, 8080)),
            (&format!("{ROW_PREFIX}9090"), &row(1001, 9090)),
        ])
        .unwrap();
    let approved = Arc::new(Approved::new());
    r.attach_listeners(approved.clone());
    assert_eq!(
        approved.get(8080),
        Some(Listener::Account(Account::Uid(1001)))
    );
    assert_eq!(approved.get(9090), None);
    assert_eq!(r.listener_approvals().len(), 1);
    // The client moves to another port: the approval goes with the save,
    // in memory, in the listing and in the store.
    save("http://127.0.0.1:8081/");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let gone = approved.get(8080).is_none()
            && r.listener_approvals().is_empty()
            && rows(&r.store).is_empty();
        if gone {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the approval stayed");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[test]
fn a_program_approval_takes_the_place_of_a_kept_account() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let holding = held(account(1001));
    let l = listeners(approved.clone(), db.clone(), holding.clone());
    l.named("http://127.0.0.1:9696/").unwrap();
    l.approve(9696, &Listener::Account(Account::Uid(1001)).id())
        .unwrap();
    assert_eq!(rows(&db).len(), 1);
    *holding.lock().unwrap() = program(40);
    let named = l.named("http://127.0.0.1:9696/").unwrap();
    l.approve(9696, &named.id).unwrap();
    // The program's approval is the port's one: no kept row brings the
    // account's back at the next start.
    assert!(rows(&db).is_empty());
    let fresh = Arc::new(Approved::new());
    listeners(fresh.clone(), db, held(None)).restore(&[9696]);
    assert_eq!(fresh.get(9696), None);
}

#[test]
fn at_start_the_guided_approval_for_a_port_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &Listener::Account(Account::Uid(1001)).id())
        .unwrap();
    // At the next start, the guided path read back its own approval for
    // the port first.
    let fresh = Arc::new(Approved::new());
    let guided = Listener::Account(Account::Uid(1002));
    fresh.set(8080, guided.clone());
    let again = listeners(fresh.clone(), db.clone(), held(None));
    again.restore(&[8080]);
    assert_eq!(fresh.get(8080), Some(guided));
    assert!(again.list().is_empty());
    assert!(rows(&db).is_empty());
    // The same approval is no conflict.
    let fresh = Arc::new(Approved::new());
    let l = listeners(Arc::new(Approved::new()), db.clone(), held(account(1001)));
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &Listener::Account(Account::Uid(1001)).id())
        .unwrap();
    fresh.set(8080, Listener::Account(Account::Uid(1001)));
    listeners(fresh.clone(), db, held(None)).restore(&[8080]);
    assert_eq!(fresh.get(8080), Some(Listener::Account(Account::Uid(1001))));
}

#[test]
fn a_port_the_guided_path_takes_has_no_approval_made_here() {
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &Listener::Account(Account::Uid(1001)).id())
        .unwrap();
    // The guided path approves the same listener for the port.
    let same = Listener::Account(Account::Uid(1001));
    l.release(8080, Some(same.clone()));
    assert!(l.list().is_empty());
    assert!(rows(&db).is_empty());
    assert!(!l.remove(8080));
    assert_eq!(approved.get(8080), Some(same));
}

/// An approval here and the guided path's change for the same port, in
/// either order the lock lets them run: what's in force is the guided
/// path's, or one the listing shows, and a kept row is only ever the
/// listed one's.
#[test]
fn an_approval_here_and_the_guided_path_take_turns_on_a_port() {
    let guided = Listener::Account(Account::Uid(1002));
    let ours = Listener::Account(Account::Uid(1001));
    let shown = |l: &Listeners| l.list().into_iter().map(|c| c.id).collect::<Vec<_>>();
    // The approval here lands between the guided path's write and its
    // change in force; then the guided path approves, or takes back.
    for next in [Some(guided.clone()), None] {
        let dir = tempfile::tempdir().unwrap();
        let (approved, db) = (Arc::new(Approved::new()), store(&dir));
        let l = listeners(approved.clone(), db.clone(), held(account(1001)));
        l.named("http://127.0.0.1:8080/").unwrap();
        l.approve(8080, &ours.id()).unwrap();
        l.release(8080, next.clone());
        assert_eq!(approved.get(8080), next);
        assert!(shown(&l).is_empty());
        assert!(rows(&db).is_empty());
        assert!(!l.remove(8080));
        assert_eq!(approved.get(8080), next);
    }
    // The guided path first, then the approval here: it's listed and kept.
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    l.release(8080, Some(guided));
    l.named("http://127.0.0.1:8080/").unwrap();
    l.approve(8080, &ours.id()).unwrap();
    assert_eq!(approved.get(8080), Some(ours.clone()));
    assert_eq!(shown(&l), [ours.id()]);
    assert_eq!(rows(&db).len(), 1);
}

/// The guided path's change made while an approval here is part way
/// through (held at its read of the port) waits for it, then wins.
#[test]
fn the_guided_path_waits_for_an_approval_here_part_way_through() {
    use std::sync::Barrier;
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let reading = Arc::new(Mutex::new(None::<Arc<(Barrier, Barrier)>>));
    let park = reading.clone();
    let l = Arc::new(Listeners::new(approved.clone(), db.clone()).reading(
        move |_| {
            if let Some(b) = park.lock().unwrap().take() {
                b.0.wait();
                b.1.wait();
            }
            Some(Listening {
                own: Account::Uid(OWN),
                holders: account(1001).into_iter().collect(),
                console: Some(CONSOLE),
            })
        },
        || Some(Vec::new()),
        |_, _| Vec::new(),
    ));
    l.named("http://127.0.0.1:8080/").unwrap();
    let gates = Arc::new((Barrier::new(2), Barrier::new(2)));
    *reading.lock().unwrap() = Some(gates.clone());
    let approving = {
        let l = l.clone();
        std::thread::spawn(move || l.approve(8080, &Listener::Account(Account::Uid(1001)).id()))
    };
    // The approval holds its lock and is reading the port.
    gates.0.wait();
    let guided = Listener::Account(Account::Uid(1002));
    let releasing = {
        let (l, g) = (l.clone(), guided.clone());
        std::thread::spawn(move || l.release(8080, Some(g)))
    };
    gates.1.wait();
    approving.join().unwrap().unwrap();
    releasing.join().unwrap();
    assert_eq!(approved.get(8080), Some(guided));
    assert!(l.list().is_empty());
    assert!(rows(&db).is_empty());
}

/// The indexer manager source's saved address keeps an approval as a
/// download client's does: read back at a start, taken back when the
/// address moves to another port or the source is purged. A port it
/// doesn't name isn't covered, and settings a start would refuse name none.
#[test]
fn the_sources_saved_port_keeps_its_approval_alone() {
    use super::{saved_ports, source_config};
    use crate::settings::integrations::Integrations;
    use lodestar_sources_plugins::prowlarr;
    use lodestar_store::SourceSetting;
    let dir = tempfile::tempdir().unwrap();
    let (approved, db) = (Arc::new(Approved::new()), store(&dir));
    let source = db
        .lock()
        .unwrap()
        .register_source(prowlarr::ID, "0", 1)
        .unwrap();
    let save = |url: Option<&str>| {
        let json = url.map(|u| format!(r#"{{"url":"{u}","manager":"prowlarr"}}"#));
        db.lock()
            .unwrap()
            .set_source_settings(source, &[(SourceSetting::Config, json.as_deref())])
            .unwrap();
    };
    let none = Integrations::default();
    let id = Listener::Account(Account::Uid(1001)).id();
    let l = listeners(approved.clone(), db.clone(), held(account(1001)));
    assert_eq!(l.ports(&none), Some(vec![]));
    save(Some("http://127.0.0.1:9696"));
    assert_eq!(l.ports(&none), Some(vec![9696]));
    for port in [9696, 9117] {
        l.named(&format!("http://127.0.0.1:{port}/")).unwrap();
        l.approve(port, &id).unwrap();
    }
    // Only the saved port's stays, now and at the next start.
    l.sweep(&l.ports(&none).unwrap());
    assert!(approved.get(9696).is_some());
    assert_eq!(approved.get(9117), None);
    let fresh = Arc::new(Approved::new());
    let next = listeners(fresh.clone(), db.clone(), held(None));
    next.restore(&next.ports(&none).unwrap());
    assert_eq!(fresh.get(9696), Some(Listener::Account(Account::Uid(1001))));
    // Another port, then no settings at all (a purge drops them).
    l.remove(9696);
    for moved in [Some("http://127.0.0.1:9697"), None] {
        save(Some("http://127.0.0.1:9696"));
        l.named("http://127.0.0.1:9696/").unwrap();
        l.approve(9696, &id).unwrap();
        save(moved);
        l.sweep(&l.ports(&none).unwrap());
        assert_eq!(approved.get(9696), None, "{moved:?}");
        assert!(rows(&db).is_empty(), "{moved:?}");
    }
    assert_eq!(source_config(&db.lock().unwrap()).unwrap(), None);
    assert!(saved_ports(&none, Some("not json")).is_empty());
}
