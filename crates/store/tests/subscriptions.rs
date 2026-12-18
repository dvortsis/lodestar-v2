//! Blocklist subscriptions (§20.13).

use lodestar_store::{NewSubscription, Refresh, Store, StoreConfig};

fn new<'a>(url: &'a str) -> NewSubscription<'a> {
    NewSubscription {
        url,
        name: "List",
        kind: 1,
        format: Some("p2p"),
        action: 4,
        floor: false,
        interval_secs: 86_400,
    }
}

#[test]
fn lifecycle() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let id = s.add_subscription(&new("https://a/list.gz")).unwrap();
    assert_eq!(s.add_subscription(&new("https://a/list.gz")).unwrap(), id);
    let other = s.add_subscription(&new("https://b/list")).unwrap();
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!(
        (sub.status.as_str(), sub.entries, sub.enabled),
        ("new", 0, true)
    );

    s.record_refresh(
        id,
        100,
        &Refresh::Updated {
            data: b"v1",
            entries: 10,
            etag: Some("\"e1\""),
            last_modified: None,
        },
    )
    .unwrap();
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!((sub.status.as_str(), sub.entries), ("ok", 10));
    assert_eq!(sub.etag.as_deref(), Some("\"e1\""));
    assert_eq!(sub.updated_at, Some(100));

    // A suspicious version waits; the applied one stays.
    s.record_refresh(
        id,
        200,
        &Refresh::Held {
            data: b"v2",
            entries: 1,
            etag: Some("\"e2\""),
            last_modified: None,
            why: "shrank by 90%",
        },
    )
    .unwrap();
    s.record_refresh(id, 250, &Refresh::Unchanged).unwrap();
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!((sub.status.as_str(), sub.entries), ("held", 10));
    assert_eq!(s.subscription_data(id, false).unwrap().unwrap(), b"v1");
    assert_eq!(s.subscription_data(id, true).unwrap().unwrap(), b"v2");
    assert!(s.resolve_held_gated(id, true, 300, None).unwrap());
    assert!(!s.resolve_held_gated(id, true, 300, None).unwrap());
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!((sub.status.as_str(), sub.entries), ("ok", 1));
    assert_eq!(s.subscription_data(id, false).unwrap().unwrap(), b"v2");
    assert!(s.subscription_data(id, true).unwrap().is_none());

    s.record_refresh(other, 300, &Refresh::Failed("HTTP 404"))
        .unwrap();
    let sub = s.subscription(other).unwrap().unwrap();
    assert_eq!(
        (sub.status.as_str(), sub.error.as_deref()),
        ("error", Some("HTTP 404"))
    );

    assert!(s.set_subscription_enabled(id, false).unwrap());
    assert!(!s.subscription(id).unwrap().unwrap().enabled);
    assert!(s.remove_subscription(id).unwrap());
    assert!(s.subscription_data(id, false).unwrap().is_none());
    assert_eq!(s.subscriptions().unwrap().len(), 1);
}

#[test]
fn gate_window_is_kept_with_an_applied_version_and_cleared_on_accept() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let id = s.add_subscription(&new("https://a/list")).unwrap();
    assert_eq!(s.subscription(id).unwrap().unwrap().gate, None);
    let updated = Refresh::Updated {
        data: b"v1",
        entries: 10,
        etag: None,
        last_modified: None,
    };
    s.record_refresh_gated(id, 100, &updated, Some(b"w1"))
        .unwrap();
    assert_eq!(
        s.subscription(id).unwrap().unwrap().gate.as_deref(),
        Some(&b"w1"[..])
    );
    // Anything but an applied version leaves the window as it is.
    let held = Refresh::Held {
        data: b"v2",
        entries: 1,
        etag: None,
        last_modified: None,
        why: "held",
    };
    s.record_refresh_gated(id, 200, &held, Some(b"w2")).unwrap();
    s.record_refresh_gated(id, 250, &Refresh::Unchanged, Some(b"w3"))
        .unwrap();
    s.record_refresh_gated(id, 260, &Refresh::Failed("x"), Some(b"w4"))
        .unwrap();
    assert_eq!(
        s.subscription(id).unwrap().unwrap().gate.as_deref(),
        Some(&b"w1"[..])
    );
    // Declining the held version keeps it; accepting one clears it.
    s.record_refresh(id, 300, &held).unwrap();
    assert!(s.resolve_held_gated(id, false, 310, None).unwrap());
    assert!(s.subscription(id).unwrap().unwrap().gate.is_some());
    s.record_refresh(id, 320, &held).unwrap();
    assert!(s.resolve_held_gated(id, true, 330, None).unwrap());
    assert_eq!(s.subscription(id).unwrap().unwrap().gate, None);
    // Or keeps the window it's given.
    s.record_refresh(id, 340, &held).unwrap();
    assert!(s.resolve_held_gated(id, true, 350, Some(b"w5")).unwrap());
    assert_eq!(
        s.subscription(id).unwrap().unwrap().gate.as_deref(),
        Some(&b"w5"[..])
    );
}
