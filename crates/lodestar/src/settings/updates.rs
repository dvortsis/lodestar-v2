//! Updates (§12.2, owner §2.13): off until chosen; then check and notify,
//! install automatically, or leave it to the container image. All live:
//! the update engine follows the section.
//!
//! - `security_fixes` is a sentinel (no field may be nullable): `auto` is
//!   on under `auto` and off under `notify`, and it never applies under
//!   `image` or `off`. `GET /updates` gives the effective value.
//! - `image` is offered only where the deployment is Docker or Unraid.
//! - The window is `HH:MM-HH:MM` in the host's local time, wrapping
//!   midnight if its end is earlier; a start equal to its end is refused.
//! - Notify me (`notify_*`) is stored; delivery waits for the
//!   notification channels.

use lodestar_api::system::DeploymentKind;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Auto, Danger, Field, Section};
use crate::config::{ChannelMoved, Config, SecurityFixes, UpdateChannel, UpdateLevel, UpdateMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Notify,
    Auto,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Fixes,
    Features,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    Auto,
    On,
    Off,
}

// The update channel: Stable or Beta. 1.0 offers no Nightly
// (`docs/owner-decisions.md` §2.113, item 3), so a patch, preview or
// import naming it is refused with a message that says so. A value an
// earlier build saved is rewritten to `beta` at start (`move_nightly`),
// and `config.toml` or the environment's `nightly` reads as Beta
// (`config::UpdateChannel`). Undocumented, so the schema stays inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase", try_from = "ChannelWord")]
pub enum Channel {
    Stable,
    Beta,
}

/// What a patch may say: the offered channels, and `nightly` only to be
/// refused by name.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ChannelWord {
    Stable,
    Beta,
    Nightly,
}

/// The refusal of `nightly`, as a save, preview or import reports it.
pub(crate) const NIGHTLY_NOT_OFFERED: &str =
    "Nightly isn't offered in this version: choose stable or beta";

impl TryFrom<ChannelWord> for Channel {
    type Error = &'static str;
    fn try_from(w: ChannelWord) -> Result<Self, Self::Error> {
        match w {
            ChannelWord::Stable => Ok(Channel::Stable),
            ChannelWord::Beta => Ok(Channel::Beta),
            // For 1.1: Nightly returns with its signing key.
            ChannelWord::Nightly => Err(NIGHTLY_NOT_OFFERED),
        }
    }
}

impl Channel {
    /// The update crate's channel (the engine's, Unix only). Never
    /// Nightly: no value of this type names it.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn update(self) -> lodestar_update::Channel {
        match self {
            Channel::Stable => lodestar_update::Channel::Stable,
            Channel::Beta => lodestar_update::Channel::Beta,
        }
    }
}

/// The section. Enum fields are undocumented here so their schema stays
/// inline (no `oneOf` wrapper).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Updates {
    #[schema(inline)]
    pub mode: Mode,
    #[schema(inline)]
    pub level: Level,
    #[schema(inline)]
    pub security_fixes: Security,
    #[schema(inline)]
    pub channel: Channel,
    /// Days a release waits after its date before it installs
    /// automatically (0–14). Security fixes don't wait.
    pub wait_days: u32,
    /// When automatic installs happen, local time, `HH:MM-HH:MM`.
    pub window: String,
    /// Install releases that rebuild the search index.
    pub allow_reindex: bool,
    /// Notify me before an automatic install. Stored; delivery comes
    /// with the notification channels.
    pub notify_before: bool,
    /// Notify me after an update.
    pub notify_after: bool,
    /// Notify me when an update fails or is rolled back.
    pub notify_failure: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Updates::from_config(&Config::default())
    }
}

impl Updates {
    /// Whether security fixes install automatically, as `security_fixes`
    /// and `mode` together have it.
    pub fn security_effective(&self) -> bool {
        match (self.mode, self.security_fixes) {
            (Mode::Off | Mode::Image, _) => false,
            (_, Security::On) => true,
            (_, Security::Off) => false,
            (m, Security::Auto) => m == Mode::Auto,
        }
    }
}

impl Section for Updates {
    const SECTION: &'static str = "updates";
    const FIELDS: &'static [Field] = &[
        Field::new("mode")
            .file("updates.mode")
            .env("LODESTAR_UPDATES")
            .group("updates")
            .widget("radio")
            .keywords(),
        Field::new("level")
            .file("updates.level")
            .env("LODESTAR_UPDATES_LEVEL")
            .group("updates")
            .widget("radio"),
        Field::new("security_fixes")
            .file("updates.security_fixes")
            .env("LODESTAR_UPDATES_SECURITY_FIXES")
            .group("updates")
            .auto(Auto::Str("auto")),
        Field::new("wait_days")
            .file("updates.wait_days")
            .env("LODESTAR_UPDATES_WAIT_DAYS")
            .range(0, 14)
            .group("schedule")
            .unit("days"),
        Field::new("window")
            .file("updates.window")
            .env("LODESTAR_UPDATES_WINDOW")
            .group("schedule")
            .format("time-range"),
        Field::new("allow_reindex")
            .file("updates.allow_reindex")
            .env("LODESTAR_UPDATES_ALLOW_REINDEX")
            .group("schedule")
            .advanced(),
        Field::new("channel")
            .file("updates.channel")
            .env("LODESTAR_UPDATES_CHANNEL")
            .group("updates")
            .advanced()
            .danger(Danger::Disruptive),
        Field::new("notify_before")
            .file("updates.notify_before")
            .env("LODESTAR_UPDATES_NOTIFY_BEFORE")
            .group("notify"),
        Field::new("notify_after")
            .file("updates.notify_after")
            .env("LODESTAR_UPDATES_NOTIFY_AFTER")
            .group("notify"),
        Field::new("notify_failure")
            .file("updates.notify_failure")
            .env("LODESTAR_UPDATES_NOTIFY_FAILURE")
            .group("notify"),
    ];

    fn from_config(config: &Config) -> Self {
        let u = &config.updates;
        Updates {
            mode: match u.mode {
                UpdateMode::Off => Mode::Off,
                UpdateMode::Notify => Mode::Notify,
                UpdateMode::Auto => Mode::Auto,
                UpdateMode::Image => Mode::Image,
            },
            level: match u.level {
                UpdateLevel::Fixes => Level::Fixes,
                UpdateLevel::Features => Level::Features,
                UpdateLevel::All => Level::All,
            },
            security_fixes: match u.security_fixes {
                SecurityFixes::Auto => Security::Auto,
                SecurityFixes::On => Security::On,
                SecurityFixes::Off => Security::Off,
            },
            channel: match u.channel {
                UpdateChannel::Stable => Channel::Stable,
                UpdateChannel::Beta => Channel::Beta,
            },
            wait_days: u.wait_days,
            window: u.window.clone(),
            allow_reindex: u.allow_reindex,
            notify_before: u.notify_before,
            notify_after: u.notify_after,
            notify_failure: u.notify_failure,
        }
    }

    fn apply(&self, field: &str, config: &mut Config) {
        let u = &mut config.updates;
        match field {
            "mode" => {
                u.mode = match self.mode {
                    Mode::Off => UpdateMode::Off,
                    Mode::Notify => UpdateMode::Notify,
                    Mode::Auto => UpdateMode::Auto,
                    Mode::Image => UpdateMode::Image,
                }
            }
            "level" => {
                u.level = match self.level {
                    Level::Fixes => UpdateLevel::Fixes,
                    Level::Features => UpdateLevel::Features,
                    Level::All => UpdateLevel::All,
                }
            }
            "security_fixes" => {
                u.security_fixes = match self.security_fixes {
                    Security::Auto => SecurityFixes::Auto,
                    Security::On => SecurityFixes::On,
                    Security::Off => SecurityFixes::Off,
                }
            }
            "channel" => {
                u.channel = match self.channel {
                    Channel::Stable => UpdateChannel::Stable,
                    Channel::Beta => UpdateChannel::Beta,
                };
                // A saved channel is the one followed: whatever the file
                // said, nothing was moved from it.
                u.channel_moved = None;
            }
            "wait_days" => u.wait_days = self.wait_days,
            "window" => u.window = self.window.clone(),
            "allow_reindex" => u.allow_reindex = self.allow_reindex,
            "notify_before" => u.notify_before = self.notify_before,
            "notify_after" => u.notify_after = self.notify_after,
            "notify_failure" => u.notify_failure = self.notify_failure,
            _ => {}
        }
    }

    fn check(&self, field: &str) -> Result<(), String> {
        self.check_on(field, crate::system::info::deployment_here().kind)
    }
}

impl Updates {
    /// [`Section::check`] for an installation of `kind`.
    fn check_on(&self, field: &str, kind: DeploymentKind) -> Result<(), String> {
        match field {
            "window" => crate::update::window::Window::parse(&self.window).map(|_| ()),
            "mode" if self.mode == Mode::Image => image_ok(kind),
            _ => Ok(()),
        }
    }
}

/// The Updates screen's notice that the channel was moved from Nightly
/// to Beta at this start: shown while `moved` and the channel is still
/// Beta (choosing Stable ends it; so does the next start once nothing
/// says `nightly`).
pub fn moved_notice(moved: bool, channel: Channel) -> Option<&'static str> {
    (moved && channel == Channel::Beta).then_some("channel_moved")
}

/// Rewrites a `nightly` channel an earlier build saved in the app to
/// `beta`, with the section's revision, in one transaction, before the
/// sections load (`docs/owner-decisions.md` §2.113, item 3). Rewritten
/// rather than read as Beta each time, so the stale value can't come back
/// to life in a later version that offers Nightly again. Returns whether
/// it did.
pub(super) fn move_nightly(
    store: &mut lodestar_store::Store,
) -> Result<bool, lodestar_store::Error> {
    let field = super::key(Updates::SECTION, "channel");
    let Some(text) = store.setting_text(&field)? else {
        return Ok(false);
    };
    if serde_json::from_str::<String>(&text).ok().as_deref() != Some("nightly") {
        return Ok(false);
    }
    let rev_key = super::revision_key(Updates::SECTION);
    // An unreadable revision restarts at 0, as `Registry::register` does,
    // and says so the same way.
    let revision = match store.setting_text(&rev_key)? {
        Some(t) => t.parse::<u64>().unwrap_or_else(|_| {
            lodestar_log::log_event!(
                crate::logging::events::SETTINGS_REVISION_RESET,
                section = Updates::SECTION
            );
            0
        }),
        None => 0,
    } + 1;
    let revision = revision.to_string();
    store.update_settings_text(
        &[
            (field.as_str(), "\"beta\""),
            (rev_key.as_str(), revision.as_str()),
        ],
        &[],
    )?;
    Ok(true)
}

/// Where the channel this start follows was moved from Nightly to Beta,
/// if it was: the environment's or the file's `nightly`
/// ([`Config`]'s `updates.channel_moved`), or a saved one `move_nightly`
/// rewrote. A value that shadows the moved one (a saved channel over the
/// file's, the environment's over a saved one) means nothing moved.
pub(super) fn channel_moved(
    config: &Config,
    saved_nightly: bool,
    registry: &super::Registry,
) -> Option<ChannelMoved> {
    use lodestar_api::settings::SettingSource;
    let source = registry
        .find(Updates::SECTION)?
        .values()
        .fields
        .get("channel")?
        .source;
    match source {
        SettingSource::Env | SettingSource::File => config.updates.channel_moved,
        SettingSource::Db => saved_nightly.then_some(ChannelMoved::Db),
        SettingSource::Default => None,
    }
}

/// `image` means the container image updates Lodestar, so it's only for
/// a container.
pub(crate) fn image_ok(kind: DeploymentKind) -> Result<(), String> {
    match kind {
        DeploymentKind::Docker | DeploymentKind::Unraid => Ok(()),
        _ => Err(
            "\"image\" is for Docker and Unraid, where the container image updates \
                  Lodestar"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default() {
        let u = Updates::default();
        assert_eq!(
            (u.mode, u.level, u.security_fixes, u.channel),
            (Mode::Off, Level::Fixes, Security::Auto, Channel::Stable)
        );
        assert_eq!((u.wait_days, u.window.as_str()), (3, "03:00-05:00"));
        assert!(u.allow_reindex && !u.notify_before && u.notify_after && u.notify_failure);
    }

    #[test]
    fn security_fixes_follow_the_mode() {
        let with = |mode, security_fixes| Updates {
            mode,
            security_fixes,
            ..Updates::default()
        };
        assert!(with(Mode::Auto, Security::Auto).security_effective());
        assert!(!with(Mode::Notify, Security::Auto).security_effective());
        assert!(with(Mode::Notify, Security::On).security_effective());
        assert!(!with(Mode::Auto, Security::Off).security_effective());
        for m in [Mode::Off, Mode::Image] {
            assert!(!with(m, Security::On).security_effective(), "{m:?}");
        }
    }

    #[test]
    fn image_is_only_for_containers_and_windows_are_checked() {
        assert!(image_ok(DeploymentKind::Docker).is_ok());
        assert!(image_ok(DeploymentKind::Unraid).is_ok());
        for k in [
            DeploymentKind::Systemd,
            DeploymentKind::Tarball,
            DeploymentKind::WindowsService,
            DeploymentKind::Unknown,
        ] {
            assert!(image_ok(k).is_err(), "{k:?}");
        }
        let image = Updates {
            mode: Mode::Image,
            ..Updates::default()
        };
        assert!(image.check_on("mode", DeploymentKind::Systemd).is_err());
        assert!(image.check_on("mode", DeploymentKind::Unraid).is_ok());
        assert!(
            Updates::default()
                .check_on("mode", DeploymentKind::Systemd)
                .is_ok()
        );
        let bad = Updates {
            window: "05:00-05:00".into(),
            ..Updates::default()
        };
        assert!(bad.check("window").is_err());
        assert!(Updates::default().check("window").is_ok());
    }

    mod registry {
        use std::path::Path;
        use std::sync::{Arc, Mutex};

        use lodestar_api::settings::{SettingSource, SettingsApi, SettingsError, SettingsPatch};
        use lodestar_store::{Store, StoreConfig};
        use serde_json::{Value, json};
        use tokio::sync::watch;

        use super::super::{Mode, Updates};
        use crate::config::{ChannelMoved, Config};
        use crate::settings::Registry;

        fn registry(dir: &Path, env: &'static [(&'static str, &'static str)]) -> Registry {
            let config = Config::load(None, |k: &str| {
                if k == "LODESTAR_DATA_DIR" {
                    return Some(dir.display().to_string());
                }
                env.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            })
            .unwrap();
            let store = Store::open(dir.join("t.db"), StoreConfig::default()).unwrap();
            Registry::load(&config, Arc::new(Mutex::new(store))).unwrap()
        }

        fn patch(v: Value) -> SettingsPatch {
            SettingsPatch(v.as_object().unwrap().clone())
        }

        /// [`registry`] over a store holding `saved` rows (key, JSON
        /// text) and a `config.toml` of `file`, if given.
        fn registry_over(
            dir: &Path,
            env: &'static [(&'static str, &'static str)],
            file: Option<&str>,
            saved: &[(&str, &str)],
        ) -> Registry {
            if let Some(text) = file {
                std::fs::write(dir.join("config.toml"), text).unwrap();
            }
            let mut store = Store::open(dir.join("t.db"), StoreConfig::default()).unwrap();
            store.update_settings_text(saved, &[]).unwrap();
            drop(store);
            registry(dir, env)
        }

        fn channel(r: &Registry) -> (Value, SettingSource) {
            let f = &r.section("updates").unwrap().fields["channel"];
            (f.value.clone(), f.source)
        }

        /// 1.0 offers no Nightly (owner-decisions §2.113, item 3): a save,
        /// a preview and an import of it are refused by name, and nothing
        /// is saved.
        #[test]
        fn nightly_is_refused_from_the_api() {
            use lodestar_api::settings::{SettingsBatch, SettingsImport};
            let dir = tempfile::tempdir().unwrap();
            let r = registry(dir.path(), &[]);
            let refused = |e: &SettingsError| {
                matches!(e, SettingsError::Invalid { field, message }
                    if field == "channel" && message.contains(super::super::NIGHTLY_NOT_OFFERED))
            };
            let e = r
                .patch("updates", patch(json!({ "channel": "nightly" })))
                .unwrap_err();
            assert!(refused(&e), "{e:?}");
            let batch = SettingsBatch(
                [(
                    "updates".to_string(),
                    patch(json!({ "channel": "nightly" })),
                )]
                .into(),
            );
            let e = r.preview(batch).unwrap_err();
            assert!(refused(&e.error), "{:?}", e.error);
            for dry_run in [true, false] {
                let import = SettingsImport {
                    toml: "[updates]\nchannel = \"nightly\"\n".into(),
                    ..SettingsImport::default()
                };
                let e = r.import(import, dry_run).unwrap_err();
                assert!(refused(&e.error), "{:?}", e.error);
            }
            assert_eq!(channel(&r), (json!("stable"), SettingSource::Default));
            assert_eq!(r.channel_moved(), None);
            // Stable and Beta still save.
            for ok in ["beta", "stable"] {
                r.patch("updates", patch(json!({ "channel": ok }))).unwrap();
                assert_eq!(channel(&r).0, json!(ok));
            }
        }

        /// A saved `nightly` is rewritten to `beta` once, with the
        /// section's revision; the next start finds nothing to move.
        #[test]
        fn a_saved_nightly_is_rewritten_to_beta() {
            let dir = tempfile::tempdir().unwrap();
            let r = registry_over(
                dir.path(),
                &[],
                None,
                &[
                    ("settings.updates.channel", "\"nightly\""),
                    ("settings.updates#revision", "4"),
                ],
            );
            assert_eq!(channel(&r), (json!("beta"), SettingSource::Db));
            assert_eq!(r.section("updates").unwrap().revision, 5);
            assert_eq!(r.channel_moved(), Some(ChannelMoved::Db));
            drop(r);
            let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
            assert_eq!(
                store
                    .setting_text("settings.updates.channel")
                    .unwrap()
                    .as_deref(),
                Some("\"beta\"")
            );
            drop(store);
            let again = registry(dir.path(), &[]);
            assert_eq!(channel(&again), (json!("beta"), SettingSource::Db));
            assert_eq!(again.section("updates").unwrap().revision, 5);
            assert_eq!(again.channel_moved(), None);
        }

        /// `nightly` in the file or the environment reads as Beta at each
        /// start; a value that shadows it means nothing moved.
        #[test]
        fn a_nightly_file_or_environment_follows_beta() {
            const FILE: &str = "[updates]\nchannel = \"nightly\"\n";
            let dir = tempfile::tempdir().unwrap();
            let r = registry_over(dir.path(), &[], Some(FILE), &[]);
            assert_eq!(channel(&r), (json!("beta"), SettingSource::File));
            assert_eq!(r.channel_moved(), Some(ChannelMoved::File));

            let dir = tempfile::tempdir().unwrap();
            let r = registry(dir.path(), &[("LODESTAR_UPDATES_CHANNEL", "nightly")]);
            assert_eq!(channel(&r), (json!("beta"), SettingSource::Env));
            assert_eq!(r.channel_moved(), Some(ChannelMoved::Env));
            // The environment's value is followed; a saved nightly under it
            // is still rewritten.
            let dir = tempfile::tempdir().unwrap();
            let r = registry_over(
                dir.path(),
                &[("LODESTAR_UPDATES_CHANNEL", "stable")],
                None,
                &[("settings.updates.channel", "\"nightly\"")],
            );
            assert_eq!(channel(&r), (json!("stable"), SettingSource::Env));
            assert_eq!(r.channel_moved(), None);
            let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
            assert_eq!(
                store
                    .setting_text("settings.updates.channel")
                    .unwrap()
                    .as_deref(),
                Some("\"beta\"")
            );

            // A channel saved in the app shadows the file's nightly.
            let dir = tempfile::tempdir().unwrap();
            let r = registry_over(
                dir.path(),
                &[],
                Some(FILE),
                &[("settings.updates.channel", "\"stable\"")],
            );
            assert_eq!(channel(&r), (json!("stable"), SettingSource::Db));
            assert_eq!(r.channel_moved(), None);
            // What the services start with follows Beta, never Nightly.
            let dir = tempfile::tempdir().unwrap();
            let r = registry_over(dir.path(), &[], Some(FILE), &[]);
            let config = Config::load(None, |k: &str| {
                (k == "LODESTAR_DATA_DIR").then(|| dir.path().display().to_string())
            })
            .unwrap();
            let effective = r.effective_config(&config);
            assert_eq!(
                effective.updates.channel,
                crate::config::UpdateChannel::Beta
            );
            assert_eq!(r.get::<Updates>().channel, super::super::Channel::Beta);
        }

        /// One warn line per start says the channel moved, and where.
        #[test]
        fn a_moved_channel_is_logged_once() {
            #[derive(Clone, Default)]
            struct Buf(Arc<Mutex<Vec<u8>>>);
            impl std::io::Write for Buf {
                fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                    self.0.lock().unwrap().extend_from_slice(b);
                    Ok(b.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let logged = |env: &'static [(&'static str, &'static str)],
                          file: Option<&str>,
                          saved: &[(&str, &str)]| {
                let buf = Buf::default();
                let writer = buf.clone();
                let subscriber = tracing_subscriber::fmt()
                    .with_ansi(false)
                    .with_max_level(tracing::Level::TRACE)
                    .with_writer(move || writer.clone())
                    .finish();
                let dir = tempfile::tempdir().unwrap();
                tracing::subscriber::with_default(subscriber, || {
                    registry_over(dir.path(), env, file, saved);
                });
                let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
                text.lines()
                    .filter(|l| l.contains("settings.update_channel_moved"))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            const SAVED: &[(&str, &str)] = &[("settings.updates.channel", "\"nightly\"")];
            let file = logged(&[], Some("[updates]\nchannel = \"nightly\"\n"), &[]);
            assert_eq!(file.len(), 1, "{file:?}");
            assert!(
                file[0].contains("WARN") && file[0].contains("file"),
                "{file:?}"
            );
            let env = logged(&[("LODESTAR_UPDATES_CHANNEL", "nightly")], None, &[]);
            assert_eq!(env.len(), 1, "{env:?}");
            assert!(env[0].contains("env"), "{env:?}");
            let db = logged(&[], None, SAVED);
            assert_eq!(db.len(), 1, "{db:?}");
            assert!(db[0].contains("db"), "{db:?}");
            // The environment's nightly over a saved one: one line each.
            let both = logged(&[("LODESTAR_UPDATES_CHANNEL", "nightly")], None, SAVED);
            assert_eq!(both.len(), 2, "{both:?}");
            assert!(both.iter().any(|l| l.contains("env")), "{both:?}");
            assert!(both.iter().any(|l| l.contains("db")), "{both:?}");
            assert!(logged(&[("LODESTAR_UPDATES_CHANNEL", "beta")], None, &[]).is_empty());
        }

        #[test]
        fn the_moved_notice_shows_only_while_beta_is_followed() {
            use super::super::{Channel, moved_notice};
            assert_eq!(moved_notice(true, Channel::Beta), Some("channel_moved"));
            assert_eq!(moved_notice(true, Channel::Stable), None);
            assert_eq!(moved_notice(false, Channel::Beta), None);
        }

        #[test]
        fn the_environment_locks_a_field_and_null_resets_one() {
            let dir = tempfile::tempdir().unwrap();
            let r = registry(dir.path(), &[("LODESTAR_UPDATES_CHANNEL", "beta")]);
            let values = r.section("updates").unwrap();
            let f = &values.fields["channel"];
            assert_eq!(
                (&f.value, f.source, f.read_only),
                (&json!("beta"), SettingSource::Env, true)
            );
            assert!(matches!(
                r.patch("updates", patch(json!({ "channel": "stable" }))),
                Err(SettingsError::SetByEnv { ref var, .. }) if var == "LODESTAR_UPDATES_CHANNEL"
            ));
            // Saved, followed live, then reset with null.
            let live: watch::Receiver<Updates> = r.subscribe();
            r.patch(
                "updates",
                patch(json!({ "mode": "notify", "wait_days": 9 })),
            )
            .unwrap();
            assert_eq!(
                (live.borrow().mode, live.borrow().wait_days),
                (Mode::Notify, 9)
            );
            r.patch("updates", patch(json!({ "mode": null, "wait_days": null })))
                .unwrap();
            assert_eq!(
                (live.borrow().mode, live.borrow().wait_days),
                (Mode::Off, 3)
            );
            assert_eq!(
                r.section("updates").unwrap().fields["mode"].source,
                SettingSource::Default
            );
            // Out of range and badly formed values are refused.
            for bad in [
                json!({ "wait_days": 15 }),
                json!({ "window": "4-5" }),
                json!({ "mode": "on" }),
            ] {
                assert!(r.patch("updates", patch(bad.clone())).is_err(), "{bad}");
            }
        }
    }
}
