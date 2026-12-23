//! Blocklist subscriptions (§20.13).

use lodestar_store::{ListCounts, NewSubscription, Refresh, Store, StoreConfig};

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

/// A version's counts stay with it: the applied one's, a held one's, and
/// over an accept. A version recorded without them has none.
#[test]
fn counts_stay_with_their_version() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let id = s.add_subscription(&new("https://a/list")).unwrap();
    let counts = |lines, invalid, truncated| {
        Some(ListCounts {
            lines,
            invalid,
            truncated,
        })
    };
    let updated = Refresh::Updated {
        data: b"v1",
        entries: 1,
        etag: Some("e"),
        last_modified: None,
    };
    let held = Refresh::Held {
        data: b"v2",
        entries: 1,
        etag: None,
        last_modified: None,
        why: "held",
    };
    assert!(!s.list_counted(id).unwrap());
    s.record_refresh(id, 1, &updated).unwrap();
    assert!(!s.list_counted(id).unwrap());
    assert_eq!(s.list_counts(id, false).unwrap(), None);
    let (one, two) = (counts(9, 1, 0), counts(8, 4, 2));
    s.record_refresh_counted(id, 2, &updated, None, one)
        .unwrap();
    assert!(s.list_counted(id).unwrap());
    s.record_refresh_counted(id, 3, &held, None, two).unwrap();
    s.record_refresh(id, 4, &Refresh::Unchanged).unwrap();
    assert_eq!(s.list_counts(id, false).unwrap(), one);
    assert_eq!(s.list_counts(id, true).unwrap(), two);
    assert!(s.resolve_held_gated(id, true, 5, None).unwrap());
    assert_eq!(s.list_counts(id, false).unwrap(), two);
    s.note_list_checked(id, 77, "why").unwrap();
    let state = |s: &Store| {
        let sub = s.subscription(id).unwrap().unwrap();
        (sub.checked_at, sub.status, sub.error)
    };
    assert_eq!(state(&s), (Some(77), "error".into(), Some("why".into())));
    s.record_refresh(id, 78, &Refresh::Unchanged).unwrap();
    assert_eq!(state(&s), (Some(78), "unchanged".into(), None));
}

/// The same version fetched again changes none: it gets its counts, and
/// a version that isn't it is noted as uncounted for good.
#[test]
fn a_reread_only_adds_counts() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let id = s.add_subscription(&new("https://a/list")).unwrap();
    let c = ListCounts {
        lines: 3,
        invalid: 1,
        truncated: 0,
    };
    let updated = Refresh::Updated {
        data: b"v1",
        entries: 1,
        etag: None,
        last_modified: None,
    };
    let held = Refresh::Held {
        data: b"v2",
        entries: 1,
        etag: None,
        last_modified: None,
        why: "held",
    };
    s.record_refresh(id, 1, &updated).unwrap();
    s.record_refresh(id, 2, &held).unwrap();
    s.note_list_checked(id, 3, "unfinished").unwrap();
    s.record_refresh(id, 3, &Refresh::Unchanged).unwrap();
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!(
        (sub.status.as_str(), sub.error.as_deref()),
        ("held", Some("held"))
    );
    s.record_reread(id, 3, b"v2", c, Some("held")).unwrap();
    assert_eq!(s.list_counts(id, true).unwrap(), Some(c));
    assert_eq!(s.list_counts(id, false).unwrap(), None);
    let sub = s.subscription(id).unwrap().unwrap();
    assert_eq!(
        (sub.status.as_str(), sub.error.as_deref()),
        ("held", Some("held"))
    );
    // Declined: its counts go with it, and the applied version is still
    // the first one.
    assert!(s.resolve_held_gated(id, false, 4, None).unwrap());
    assert_eq!(s.list_counts(id, true).unwrap(), None);
    assert!(s.list_counted(id).unwrap());
    s.record_reread(id, 5, b"v2", c, None).unwrap();
    assert_eq!(s.list_counts(id, false).unwrap(), None);
    assert_eq!(s.subscription_data(id, false).unwrap().unwrap(), b"v1");
    assert_eq!(s.subscription(id).unwrap().unwrap().status, "unchanged");
    s.record_reread(id, 6, b"v1", c, None).unwrap();
    assert_eq!(s.list_counts(id, false).unwrap(), Some(c));
}
