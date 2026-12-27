//! What each `settings` key is to a restore (`crate::snapshots`): a
//! choice, which stays as it is in the store being replaced, or data,
//! which goes back with the library.
//!
//! Every key the program writes is in [`KEYS`]. A debug build's own
//! connections refuse to write one that isn't ([`check_writes`]), so a
//! test that saves a new setting fails until the setting is listed.

/// What a restore does with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// Something you chose, or what has to match it: it follows the store
    /// being replaced (`crate::snapshots`' `follow`).
    Choice {
        /// The first schema whose every build knows the key: a store
        /// older than that says nothing by not holding it.
        since: i64,
        unreadable: Unreadable,
    },
    /// A choice another step of the restore carries in its own way.
    Carried,
    /// The library's, or how far some work on it has got: the copy keeps
    /// its own.
    Data,
}

/// What a restore puts in the copy for a choice whose value isn't text in
/// the store being replaced. Every version reads these as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// Nothing, not the copy's own either: without it, nothing is allowed
    /// that a default doesn't allow.
    Nothing,
    /// The value as it is: it's sealed, or what reads it refuses what it
    /// can't read. (Of the cluster's, one that can't be read leaves out
    /// all: `crate::snapshots`' `follow`.)
    AsItIs,
    /// An empty text, which reads as a route that can't be read: nothing
    /// is sent by it, or directly instead.
    NoRoute,
}

use Class::{Carried, Data};
use Unreadable::{AsItIs, NoRoute, Nothing};

/// The schema of v0.5.1, the oldest release there is a rollback to.
pub(crate) const V0_5_1: i64 = 12;
/// The schema of v0.6.0.
pub(crate) const V0_6_0: i64 = 26;

const fn choice(since: i64, unreadable: Unreadable) -> Class {
    Class::Choice { since, unreadable }
}

/// Each key, or each prefix (an entry ending in `.` or `:`), by class. A
/// key is the longest entry's that it matches.
///
/// A setting added later is under `settings.` already; give it an entry of
/// its own with the schema it comes with, so that a store from before it
/// doesn't unset it.
const KEYS: &[(&str, Class)] = &[
    // The settings screens' (`lodestar`'s registry): what's saved, and
    // each section's revision. The sections v0.5.1 has, then the fields
    // they got since.
    ("settings.", choice(V0_6_0, Nothing)),
    ("settings.content.", choice(V0_5_1, Nothing)),
    ("settings.crawler.", choice(V0_5_1, Nothing)),
    ("settings.crawler.interface", choice(18, AsItIs)),
    ("settings.general.", choice(V0_5_1, Nothing)),
    ("settings.logging.", choice(V0_5_1, Nothing)),
    ("settings.network.", choice(V0_5_1, Nothing)),
    ("settings.preferences.", choice(V0_5_1, Nothing)),
    (
        "settings.preferences.group_versions",
        choice(V0_6_0, Nothing),
    ),
    ("settings.search.", choice(V0_5_1, Nothing)),
    ("settings.search.trigram", choice(V0_6_0, Nothing)),
    ("settings.storage.", choice(V0_5_1, Nothing)),
    ("settings.transport.", choice(V0_5_1, Nothing)),
    ("settings.updates.", choice(V0_5_1, Nothing)),
    // A web address not confirmed yet: with the address it's for.
    ("system.keep_or_revert.", choice(V0_5_1, Nothing)),
    // Who may call in: the hash of each webhook token, and the programs
    // approved at a port of this computer.
    ("webhooks.", choice(15, Nothing)),
    ("integrations.listener.", choice(V0_6_0, Nothing)),
    // Each source's own, by its plug-in's id; `follow` treats them as one.
    ("sources.agents.", choice(V0_6_0, Nothing)),
    ("sources.config.", choice(V0_6_0, Nothing)),
    ("sources.consent.", choice(V0_6_0, Nothing)),
    ("sources.egress.", choice(15, NoRoute)),
    ("sources.priority.", choice(V0_5_1, Nothing)),
    ("sources.schedule.", choice(V0_6_0, Nothing)),
    ("sources.secret.", choice(15, AsItIs)),
    // Each companion's own ([`class_of`] tells them apart).
    ("companions.", choice(V0_6_0, Nothing)),
    // The cluster's keys, tokens and certificates, which only make sense
    // together, and each worker's own. A standing that can't be read is a
    // quarantine.
    ("cluster.", choice(V0_6_0, AsItIs)),
    ("workers.label.", choice(V0_6_0, Nothing)),
    ("workers.prefs.", choice(V0_6_0, Nothing)),
    ("workers.standing.", choice(V0_6_0, AsItIs)),
    // Which of your rules couldn't be read, by the rules' own ids.
    ("filter.stand_ins", choice(V0_6_0, Nothing)),
    // `purges` carries these.
    ("imports.removed.", Carried),
    ("networks.purged.", Carried),
    ("sources.purged.", Carried),
    ("sources.purging.", Carried),
    ("workers.next_floor", Carried),
    ("workers.purged.", Carried),
    // `carry_packs`, `carry_lists` and `carry_holds` do these, and
    // `carry_rules` the class rules' generation.
    ("class_rules_gen", Carried),
    ("filter.cs8.link.", Carried),
    ("filter.pack_override:", Carried),
    ("filter.packs.", Carried),
    ("floor.lists.gen", Carried),
    ("floor.pending:", Carried),
    ("packs.", Carried),
    // The library's own, and work on it.
    ("claims.sigs.", Data),
    ("classify.", Data),
    ("fetch_queue_counted", Data),
    ("fetch_queue_log:", Data),
    ("fetch_queue_log_base", Data),
    ("fetch_queue_log_size", Data),
    ("fetch_queue_writes", Data),
    ("file_dict", Data),
    ("filter.clock.", Data),
    ("filter.core.", Data),
    ("filter.lists.", Data),
    ("filter.pack_scan.", Data),
    ("filter.sp4.sigs.", Data),
    ("filter.stand_in_undo", Data),
    ("first_run_at", Data),
    ("fixture_format", Data),
    ("floor.file:", Data),
    ("hot_stamp", Data),
    ("identify_sweep.", Data),
    ("lease_epoch_floor", Data),
    ("notify.", Data),
    ("pairs.gone:", Data),
    ("pairs.key_check", Data),
    ("pairs.restored", Data),
    ("pairs.swept", Data),
    ("percolator.promoted.", Data),
    ("reindex_reader:", Data),
    ("saved_verified_rewrite_v1", Data),
    ("snapshot.", Data),
    ("store.blob_check", Data),
    ("verify_feed.", Data),
];

/// `key`'s entry in [`KEYS`] and its class; `None` when it isn't listed.
pub(crate) fn listed(key: &str) -> Option<(&'static str, Class)> {
    KEYS.iter()
        .filter(|(k, _)| *k == key || k.ends_with(['.', ':']) && key.starts_with(k))
        .max_by_key(|(k, _)| k.len())
        .copied()
}

/// `key`'s class; `None` when it isn't listed.
pub(crate) fn class_of(key: &str) -> Option<Class> {
    // `companions.<id>.<what>`: an id holds no `.`.
    let companion = key
        .strip_prefix("companions.")
        .and_then(|k| k.split_once('.'));
    Some(match companion {
        Some((_, "egress")) => choice(15, NoRoute),
        Some((_, what)) if what.starts_with("secret.") => choice(V0_6_0, AsItIs),
        // After v0.6.1.
        Some((_, "pasted_for" | "login" | "login_changed" | "login_set")) => choice(28, Nothing),
        _ => listed(key)?.1,
    })
}

/// Keys the workspace's tests save that the program never does, besides
/// the starts [`check_writes`] names.
#[cfg(debug_assertions)]
const TESTS: &[&str] = &[
    "a",
    "b",
    "q",
    "cli.test",
    "configXa",
    "config_x",
    "filter.pack-override:X",
    "first_run",
    "label",
    "marker",
    "packs",
    "probe",
    "subscriptions",
];

/// Has `conn` refuse to write a `settings` key that isn't in [`KEYS`]. The
/// trigger is the connection's own (`TEMP`): no store holds it.
#[cfg(debug_assertions)]
pub(crate) fn check_writes(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function("setting_listed", 1, FunctionFlags::SQLITE_UTF8, |ctx| {
        // One that isn't UTF-8 is a test's too.
        let Ok(key) = ctx.get_raw(0).as_str() else {
            return Ok(true);
        };
        let test = TESTS.contains(&key)
            || ["test.", "config.", "junk", "p."]
                .iter()
                .any(|t| key.starts_with(t));
        Ok(listed(key).is_some() || test)
    })?;
    conn.execute_batch(
        "CREATE TEMP TRIGGER IF NOT EXISTS settings_listed BEFORE INSERT ON main.settings
         WHEN NOT setting_listed(NEW.key)
         BEGIN
             SELECT RAISE(ABORT, 'a settings key that settings_class.rs doesn''t list');
         END;",
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A key of each entry: itself, or with something after its prefix.
    pub(crate) fn samples() -> Vec<(String, Class)> {
        KEYS.iter()
            .map(|(k, _)| {
                let key = match *k {
                    "sources.secret." => format!("{k}nyaa/api_key"),
                    _ if k.starts_with("workers.") && k.ends_with('.') => format!("{k}1"),
                    _ if k.ends_with(['.', ':']) => format!("{k}nyaa"),
                    _ => (*k).to_owned(),
                };
                let class = class_of(&key).unwrap();
                (key, class)
            })
            .collect()
    }

    #[test]
    fn a_key_is_its_longest_entrys() {
        let since = |key: &str| match class_of(key) {
            Some(Class::Choice { since, .. }) => Some(since),
            _ => None,
        };
        assert_eq!(since("settings.crawler.interface"), Some(18));
        assert_eq!(since("settings.crawler.intensity"), Some(V0_5_1));
        assert_eq!(since("settings.crawler#revision"), Some(V0_6_0));
        assert_eq!(since("settings.a_later_section.field"), Some(V0_6_0));
        assert_eq!(class_of("workers.purged.7"), Some(Carried));
        assert_eq!(class_of("notify.alerts_through"), Some(Data));
        // An entry that isn't a prefix is that key alone.
        assert_eq!(class_of("file_dict"), Some(Data));
        assert_eq!(class_of("file_dict.more"), None);
        assert_eq!(class_of("unlisted.key"), None);
    }

    #[test]
    fn a_companions_rows_are_told_apart() {
        for (key, unreadable) in [
            ("companions.prowlarr.egress", NoRoute),
            ("companions.prowlarr.secret.api_key", AsItIs),
            ("companions.prowlarr.target", Nothing),
            ("companions.prowlarr.x.egress", Nothing),
        ] {
            let Some(Class::Choice { unreadable: u, .. }) = class_of(key) else {
                panic!("{key}");
            };
            assert_eq!(u, unreadable, "{key}");
        }
    }

    #[test]
    fn each_entry_is_listed_once() {
        let keys: std::collections::BTreeSet<_> = KEYS.iter().map(|(k, _)| k).collect();
        assert_eq!(keys.len(), KEYS.len());
    }

    /// A test build's connections refuse a key that isn't listed, and the
    /// store itself holds no trigger for it.
    #[test]
    fn a_key_that_isnt_listed_cant_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut store = crate::Store::open(&path, crate::StoreConfig::default()).unwrap();
        let e = store
            .set_settings_text(&[("unlisted.key", "1")])
            .unwrap_err();
        assert!(e.to_string().contains("settings_class.rs"), "{e}");
        store.set_settings_text(&[("settings.a.b", "1")]).unwrap();
        drop(store);
        let conn = rusqlite::Connection::open(&path).unwrap();
        let held: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE sql LIKE '%setting_listed%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held, 0);
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('unlisted.key', 1)",
            [],
        )
        .unwrap();
    }

    /// Every constant in the workspace that names a key like these names
    /// a listed one, also where no test saves it.
    #[test]
    fn every_key_the_sources_name_is_listed() {
        // Not `settings` keys: a tag's prefix in the index, the part of a
        // companion's key after its id, and a file.
        const OTHERS: [&str; 3] = ["file.", "secret.", "secrets.key"];
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = vec![crates];
        let (mut found, mut unlisted) = (0, Vec::new());
        while let Some(path) = files.pop() {
            if path.is_dir() {
                let skip = path
                    .file_name()
                    .is_some_and(|n| n == "target" || n == "tests");
                if !skip {
                    files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                }
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap().replace('\r', "");
            let text = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for part in text.split("const ").skip(1) {
                // `NAME: &str = "value";`
                let Some((name, rest)) = part.split_once(": &") else {
                    continue;
                };
                let named = ["KEY", "PREFIX", "SETTING", "CURSOR"];
                if name.len() > 60 || !named.iter().any(|n| name.contains(n)) {
                    continue;
                }
                let Some(value) = rest
                    .split_once(';')
                    .and_then(|(v, _)| v.split_once('='))
                    .and_then(|(_, v)| v.trim().strip_prefix('"')?.strip_suffix('"'))
                else {
                    continue;
                };
                let like_a_key = value.contains(['.', ':'])
                    && value
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b':'));
                if !like_a_key || OTHERS.contains(&value) {
                    continue;
                }
                found += 1;
                if class_of(value).is_none() {
                    unlisted.push(format!("{name} = {value:?} in {}", path.display()));
                }
            }
        }
        assert!(unlisted.is_empty(), "{unlisted:#?}");
        assert!(found > 40, "{found}: the constants are found");
    }
}
