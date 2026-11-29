//! `crawler.interface` (X-vpn-bind-ui): the field's round trip to
//! `dht.interface`, the platform's name rule through a save (Windows
//! included, since X-vpn-bind-win), the `dht.bind` rule from
//! `config.toml`, and the fail-closed saved value.

use lodestar_api::settings::{SettingSource, SettingsApi, SettingsError};
use serde_json::{Value, json};

use super::crawler::{Crawler, INVALID_INTERFACE, check_interface};
use super::tests::{config, open, patch, registry};
use crate::config::BIND_WITH_INTERFACE;

fn refused(r: &super::Registry, value: Value) -> String {
    match r.patch("crawler", patch(json!({ "interface": value }))) {
        Err(SettingsError::Invalid { field, message }) => {
            assert_eq!(field, "interface");
            message
        }
        other => panic!("{value}: {other:?}"),
    }
}

/// The rule as this platform takes it: any valid name, Windows too.
#[test]
fn the_interface_rule_as_each_platform_reads_it() {
    // Empty is any route, everywhere.
    assert_eq!(check_interface(""), Ok(()));
    // A valid name is accepted everywhere, Windows included.
    assert_eq!(check_interface("wg0"), Ok(()));
    // A newline is refused by both rules.
    assert_eq!(check_interface("wg\n0"), Err(INVALID_INTERFACE.into()));
    // Linux's rule in particular (Windows' friendly names allow these).
    #[cfg(not(windows))]
    for bad in ["a/b", "a:b", ".", "..", "has space", &"x".repeat(16)] {
        let e = check_interface(bad).unwrap_err();
        assert!(e.starts_with("Not a valid interface name"), "{bad:?}: {e}");
    }
    // Windows' friendly names: spaces inside, none at either end.
    #[cfg(windows)]
    {
        assert_eq!(check_interface("WireGuard Tunnel"), Ok(()));
        for bad in [" wg0", "wg0 ", &"x".repeat(257)] {
            assert_eq!(
                check_interface(bad),
                Err(INVALID_INTERFACE.into()),
                "{bad:?}"
            );
        }
    }
}

#[test]
fn the_interface_round_trips_to_dht_interface() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    {
        let r = registry(dir.path(), &c);
        // Empty by default: any route.
        assert_eq!(r.get::<Crawler>().interface, "");
        assert_eq!(r.effective_config(&c).dht.interface, None);
        let out = r
            .patch("crawler", patch(json!({ "interface": "wg0" })))
            .unwrap();
        assert_eq!(out.fields["interface"].source, SettingSource::Db);
        assert!(out.fields["interface"].restart_required);
        assert_eq!(out.restart_required, vec!["interface".to_string()]);
    }
    // At the next start it's the crawl's interface.
    let r = registry(dir.path(), &c);
    assert_eq!(r.get::<Crawler>().interface, "wg0");
    let eff = r.effective_config(&c);
    assert_eq!(eff.dht.interface.as_deref(), Some("wg0"));
    assert_eq!(eff.dht.crawl_interface().unwrap().unwrap().name(), "wg0");
    // Saved empty is any route again, as unset is.
    r.patch("crawler", patch(json!({ "interface": "" })))
        .unwrap();
    assert_eq!(r.effective_config(&c).dht.interface, None);
    // And null resets it.
    r.patch("crawler", patch(json!({ "interface": "tun0" })))
        .unwrap();
    r.patch("crawler", patch(json!({ "interface": null })))
        .unwrap();
    assert_eq!(r.get::<Crawler>().interface, "");
}

#[test]
fn the_file_sets_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), Some("[dht]\ninterface = \"wg0\"\n"), &[]);
    let r = registry(dir.path(), &c);
    let s = r.section("crawler").unwrap();
    assert_eq!(s.fields["interface"].value, json!("wg0"));
    assert_eq!(s.fields["interface"].source, SettingSource::File);
}

#[test]
fn invalid_names_are_refused_with_the_server_message() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    let r = registry(dir.path(), &c);
    let long = "x".repeat(if cfg!(windows) { 257 } else { 16 });
    let bad: &[&str] = if cfg!(windows) {
        &[" wg0", "wg0 ", &long]
    } else {
        &["a/b", "has space", &long]
    };
    for &bad in bad {
        let message = refused(&r, json!(bad));
        assert!(
            message.starts_with("Not a valid interface name"),
            "{message}"
        );
    }
    // Not a string.
    refused(&r, json!(7));
    // Nothing was saved.
    assert_eq!(r.get::<Crawler>().interface, "");
}

/// Windows accepts a save through the real PATCH (X-vpn-bind-win), and
/// it's the crawl's interface at the next start.
#[cfg(windows)]
#[test]
fn windows_accepts_a_saved_interface() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    registry(dir.path(), &c)
        .patch("crawler", patch(json!({ "interface": "WireGuard Tunnel" })))
        .unwrap();
    // At the next start it's the crawl's interface.
    let r = registry(dir.path(), &c);
    let eff = r.effective_config(&c);
    assert_eq!(
        eff.dht.crawl_interface().unwrap().unwrap().name(),
        "WireGuard Tunnel"
    );
    r.patch("crawler", patch(json!({ "interface": "" })))
        .unwrap();
    assert_eq!(r.effective_config(&c).dht.interface, None);
}

/// A specific `dht.bind` address in `config.toml` can't go with an
/// interface: the save says so, rather than leave a server that won't
/// start.
#[test]
fn a_specific_dht_bind_in_the_file_refuses_the_save() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(
        dir.path(),
        Some("[dht]\nbind = [\"192.0.2.5:6881\"]\n"),
        &[],
    );
    let r = registry(dir.path(), &c);
    let message = refused(&r, json!("wg0"));
    assert!(message.contains(BIND_WITH_INTERFACE), "{message}");
    // Empty is still fine.
    r.patch("crawler", patch(json!({ "interface": "" })))
        .unwrap();
    // An unspecified bind allows it.
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), Some("[dht]\nbind = [\"[::]:6881\"]\n"), &[]);
    registry(dir.path(), &c)
        .patch("crawler", patch(json!({ "interface": "wg0" })))
        .unwrap();
}

/// Saved when the file allowed it, then the file changed: the start
/// still fails on it (the config's own check), never crawling by any
/// route.
#[test]
fn a_file_changed_after_the_save_still_fails_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), None, &[]);
    registry(dir.path(), &c)
        .patch("crawler", patch(json!({ "interface": "wg0" })))
        .unwrap();
    let c = config(
        dir.path(),
        Some("[dht]\nbind = [\"192.0.2.5:6881\"]\n"),
        &[],
    );
    let r = registry(dir.path(), &c);
    assert_eq!(r.get::<Crawler>().interface, "wg0");
    let e = r.effective_config(&c).dht.crawl_interface().unwrap_err();
    assert!(e.to_string().contains(BIND_WITH_INTERFACE), "{e}");
    assert!(
        e.to_string()
            .contains("lodestar settings reset crawler.interface"),
        "{e}"
    );
}

/// A saved value that's invalid at load (a hand edit, an older rule, or
/// data moved between platforms) is kept, so the start fails on it instead of
/// crawling by any route; every other invalid saved value is skipped.
#[test]
fn an_invalid_saved_interface_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    // Invalid by this platform's rule: Windows' leading space, Linux's `/`.
    let bad = if cfg!(windows) { " wg0" } else { "a/b" };
    open(dir.path())
        .lock()
        .unwrap()
        .set_settings_text(&[
            ("settings.crawler.interface", &format!("\"{bad}\"")),
            ("settings.crawler.timeout_secs", "9999"),
        ])
        .unwrap();
    let c = config(dir.path(), None, &[]);
    let r = registry(dir.path(), &c);
    let crawler = r.get::<Crawler>();
    assert_eq!(crawler.interface, bad);
    // The other invalid value is skipped as before.
    assert_eq!(crawler.timeout_secs, Crawler::default().timeout_secs);
    let e = r.effective_config(&c).dht.crawl_interface().unwrap_err();
    assert!(e.to_string().starts_with("dht.interface"), "{e}");
    assert!(
        e.to_string()
            .contains("lodestar settings reset crawler.interface"),
        "{e}"
    );
    // A reset removes it, and the next start is any route.
    r.patch("crawler", patch(json!({ "interface": null })))
        .unwrap();
    let r = registry(dir.path(), &c);
    assert_eq!(r.get::<Crawler>().interface, "");
    assert!(
        r.effective_config(&c)
            .dht
            .crawl_interface()
            .unwrap()
            .is_none()
    );
}

/// A value that isn't even a string (a hand edit), or isn't JSON, can't
/// be kept, so it's replaced by the field's poison: the start fails on it
/// as on any invalid name, never crawling by any route.
#[test]
fn an_untyped_saved_interface_fails_closed_too() {
    for text in ["7", "null", "not json"] {
        let dir = tempfile::tempdir().unwrap();
        open(dir.path())
            .lock()
            .unwrap()
            .set_settings_text(&[("settings.crawler.interface", text)])
            .unwrap();
        let c = config(dir.path(), None, &[]);
        let r = registry(dir.path(), &c);
        assert_eq!(r.get::<Crawler>().interface, " /", "{text}");
        let e = r.effective_config(&c).dht.crawl_interface().unwrap_err();
        assert!(
            e.to_string()
                .contains("lodestar settings reset crawler.interface"),
            "{text}: {e}"
        );
    }
}

/// An import is a save, so it's refused the same way: here over a file's
/// specific `dht.bind`, all or nothing, on every platform.
#[test]
fn an_import_carrying_an_interface_is_refused_like_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(
        dir.path(),
        Some("[dht]\nbind = [\"192.0.2.5:6881\"]\n"),
        &[],
    );
    let r = registry(dir.path(), &c);
    let text = "lodestar_settings = 1\n[crawler]\nintensity = \"low\"\ninterface = \"wg0\"\n";
    let err = r
        .import(
            lodestar_api::settings::SettingsImport {
                toml: text.to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap_err();
    assert_eq!(err.section.as_deref(), Some("crawler"));
    match err.error {
        SettingsError::Invalid { field, message } => {
            assert_eq!(field, "interface");
            assert!(message.contains(BIND_WITH_INTERFACE), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // All or nothing: the intensity beside it wasn't saved either.
    assert_eq!(r.get::<Crawler>(), Crawler::default());
}
