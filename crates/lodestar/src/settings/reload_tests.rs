//! Saved values whose check compares fields survive a restart, whatever
//! order the store returns them in (LOGSET-01): each section with such a
//! check saves a pair, a second registry loads it over the same store, and
//! the values and sources agree. A pair that fails together is dropped
//! together, with a log line that names the field and never the value.

use std::path::Path;

use lodestar_api::settings::SettingsApi;
use serde_json::{Value, json};

use super::integrations::Integrations;
use super::logging::Logging;
use super::notifications::Notifications;
use super::tests::{config, logs, open, patch, registry};
use super::*;
use crate::config::Config;

/// Saves `body` to `section`, then loads a second registry over the same
/// store and checks it has the same values and sources, logging no saved
/// value as ignored. Returns the second registry's values and what it
/// logged.
fn round_trip(dir: &Path, c: &Config, section: &str, body: Value) -> (Value, String) {
    let r = registry(dir, c);
    r.patch(section, patch(body)).unwrap();
    let before = serde_json::to_value(&r.section(section).unwrap().fields).unwrap();
    drop(r);
    let mut after = None;
    let out = logs(|| {
        let r = registry(dir, c);
        after = Some(serde_json::to_value(&r.section(section).unwrap().fields).unwrap());
    });
    let after = after.unwrap();
    assert_eq!(after, before, "{section} after a restart");
    assert!(!out.contains("Ignoring a saved setting"), "{out}");
    (after, out)
}

/// Loads `T` from its saved rows in the store's order and reversed: both
/// give the same saved values.
fn either_order<T: Section>(dir: &Path, c: &Config) -> Map<String, Value> {
    let r = registry(dir, c);
    let mut rows = r
        .store
        .lock()
        .unwrap()
        .settings_with_prefix(&key(T::SECTION, ""))
        .unwrap();
    assert!(rows.len() >= 2, "{rows:?}");
    let load = |rows: Vec<(String, String)>| {
        let e = Entry::<T>::new(c, rows, 0, &r.sealer);
        e.lock().saved.clone()
    };
    let forward = load(rows.clone());
    rows.reverse();
    assert_eq!(load(rows), forward, "{}", T::SECTION);
    forward
}

fn value(fields: &Value, name: &str) -> Value {
    fields[name]["value"].clone()
}

#[test]
fn logging_pairs_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    // "Hashes, until I turn it off": `data` sorts before `data_until`.
    let (fields, _) = round_trip(
        dir.path(),
        &c,
        "logging",
        json!({ "data": "hashes", "data_until": -1 }),
    );
    assert_eq!(value(&fields, "data"), json!("hashes"));
    assert_eq!(value(&fields, "data_until"), json!(-1));
    assert_eq!(fields["data"]["source"], json!("db"));
    // A file larger than the default total: `file_size_mib` sorts first.
    let (fields, _) = round_trip(
        dir.path(),
        &c,
        "logging",
        json!({ "file_size_mib": 512, "file_total_mib": 1024 }),
    );
    assert_eq!(value(&fields, "file_size_mib"), json!(512));
    assert_eq!(value(&fields, "file_total_mib"), json!(1024));
    let saved = either_order::<Logging>(dir.path(), &c);
    assert_eq!(saved["file_size_mib"], json!(512));
    assert_eq!(saved["data"], json!("hashes"));
    let running = registry(dir.path(), &c).get::<Logging>();
    assert_eq!((running.file_size_mib, running.file_total_mib), (512, 1024));
}

#[test]
fn an_integrations_default_client_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    let (fields, _) = round_trip(
        dir.path(),
        &c,
        "integrations",
        json!({
            "clients": [{ "id": "home", "name": "Home", "kind": "transmission",
                          "url": "http://192.168.1.5:9091/" }],
            "default_client": "home",
        }),
    );
    assert_eq!(value(&fields, "default_client"), json!("home"));
    either_order::<Integrations>(dir.path(), &c);
}

#[test]
fn a_notifications_channel_survives_a_restart_without_its_secrets_in_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    // A login over plain SMTP is allowed only to a private address with
    // `email_allow_private`: a check across five fields.
    let (fields, out) = round_trip(
        dir.path(),
        &c,
        "notifications",
        json!({
            "email_host": "192.168.1.10", "email_security": "none",
            "email_allow_private": true, "email_from": "lodestar@example.com",
            "email_to": ["me@example.com"], "email_username": "me",
            "email_password": "pw-secret-7731",
            "ntfy_url": "http://192.168.1.5/lodestar", "ntfy_allow_private": true,
            "ntfy_token": "tk-secret-4410",
        }),
    );
    assert_eq!(value(&fields, "email_username"), json!("me"));
    assert_eq!(fields["email_password"]["source"], json!("db"));
    assert_eq!(fields["ntfy_token"]["source"], json!("db"));
    assert!(
        !out.contains("pw-secret-7731") && !out.contains("tk-secret-4410"),
        "{out}"
    );
    let saved = either_order::<Notifications>(dir.path(), &c);
    assert_eq!(saved["email_security"], json!("none"));
    let running = registry(dir.path(), &c).get::<Notifications>();
    assert_eq!(running.email_password.0, "pw-secret-7731");
}

#[test]
fn a_saved_pair_that_fails_together_is_dropped_together_without_its_values() {
    let dir = tempfile::tempdir().unwrap();
    // `data_until` alone is a valid deadline, `data` alone a valid preset;
    // together they lack a duration. Dropping `data_until` would leave
    // `data` failing too, so both go, and the next field is untouched.
    open(dir.path())
        .lock()
        .unwrap()
        .set_settings_text(&[
            ("settings.logging.data", "\"full\""),
            ("settings.logging.data_until", "0"),
            ("settings.logging.file_size_mib", "487"),
            ("settings.logging.file_total_mib", "321"),
            ("settings.logging.file_count", "7"),
        ])
        .unwrap();
    let c = config(dir.path(), None, &[]);
    let mut got = None;
    let out = logs(|| got = Some(registry(dir.path(), &c).get::<Logging>()));
    let got = got.unwrap();
    let default = Logging::from_config(&c);
    assert_eq!(
        (got.data, got.data_until),
        (default.data, default.data_until)
    );
    assert_eq!(
        (got.file_size_mib, got.file_total_mib),
        (default.file_size_mib, default.file_total_mib)
    );
    assert_eq!(got.file_count, 7);
    for f in ["data", "data_until", "file_size_mib", "file_total_mib"] {
        assert!(
            out.contains(&format!("section=logging field={f} reason=invalid")),
            "{f}: {out}"
        );
    }
    assert!(!out.contains("field=file_count"), "{out}");
    assert!(!out.contains("487") && !out.contains("321"), "{out}");
    assert!(!out.contains("\"full\"") && !out.contains("=full"), "{out}");
}

#[test]
fn a_secret_dropped_at_load_is_never_logged() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    let r = registry(dir.path(), &c);
    r.patch(
        "notifications",
        patch(json!({
            "email_host": "192.168.1.10", "email_security": "none",
            "email_allow_private": true, "email_from": "lodestar@example.com",
            "email_to": ["me@example.com"], "email_username": "me",
            "email_password": "pw-secret-9902",
        })),
    )
    .unwrap();
    drop(r);
    // A hand edit turns the private-network exception off: the login over
    // plain SMTP no longer passes, so every field the check spans that's
    // saved goes, the password with them.
    open(dir.path())
        .lock()
        .unwrap()
        .set_settings_text(&[("settings.notifications.email_allow_private", "false")])
        .unwrap();
    let mut got = None;
    let out = logs(|| got = Some(registry(dir.path(), &c).get::<Notifications>()));
    assert!(
        out.contains("section=notifications field=email_password reason=invalid"),
        "{out}"
    );
    assert!(!out.contains("pw-secret-9902"), "{out}");
    let got = got.unwrap();
    assert!(got.email_password.0.is_empty());
    // The section still loads and its own checks pass.
    for f in Notifications::FIELDS {
        assert_eq!(got.check(f.name), Ok(()), "{}", f.name);
    }
}

#[test]
fn a_fail_closed_field_that_fails_its_check_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path())
        .lock()
        .unwrap()
        .set_settings_text(&[
            ("settings.crawler.interface", "\" /\""),
            ("settings.crawler.timeout_secs", "33"),
        ])
        .unwrap();
    let c = config(dir.path(), None, &[]);
    let r = registry(dir.path(), &c);
    let saved = &r.section("crawler").unwrap().fields;
    // Kept, so the start fails on it instead of running without it.
    assert_eq!(saved["interface"].value, json!(" /"));
    assert_eq!(
        saved["interface"].source,
        lodestar_api::settings::SettingSource::Db
    );
    assert_eq!(saved["timeout_secs"].value, json!(33));
}
