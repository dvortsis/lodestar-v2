//! Self-updates (architecture §12.2), on Unix:
//!
//! - **Part 2:** `lodestar serve` as the supervisor of an overlay child,
//!   probation with journaled rollback, and the child's side of it.
//!   Nothing stages an overlay outside tests yet, so the supervisor runs
//!   the image's own code as its child.
//! - **Part 3 of 5:** the pure pieces the update engine is built on: the
//!   window, the policy, the trust file and the signed check's fetch.
//! - **Part 4 of 5:** the [`engine`] in `serve --child` (the scheduled and
//!   manual checks, the policy over what they found), `/updates`, the
//!   `updates` SSE topic and `/system`'s Updates row; [`unavailable`]
//!   answers for a fixture and Windows. Part 5 installs.
//!
//! `<data>/bin`'s files and who writes them are in [`layout`]; the exit
//! codes and the request file in [`control`]; probation's accounting in
//! [`pending`]; the rollback steps in [`journal`].
//!
//! **Windows** ([`windows`]): the same [`window`], [`policy`], [`check`]
//! request and [`trust_file`] (over a Windows [`layout`]) drive the check
//! and notification; Install installs the MSI through the update helper
//! or the portable zip itself, and a failed probation rolls back. The
//! portable build's manual Roll back still answers `not_built_yet` there.
//! Off Unix only those, [`log_events`] and [`unavailable`] (a fixture)
//! compile.

pub mod check;
#[cfg(unix)]
pub mod control;
// Shared with Windows (the MSI and the portable build).
#[cfg_attr(not(unix), allow(dead_code))]
pub mod download;
#[cfg(unix)]
pub mod engine;
#[cfg(unix)]
pub mod history;
#[cfg(unix)]
pub mod install;
#[cfg(unix)]
pub mod journal;
// Off Unix the overlay and supervisor halves aren't used.
#[cfg_attr(not(unix), allow(dead_code))]
pub mod layout;
pub mod log_events;
#[cfg(unix)]
pub mod overlay;
#[cfg(unix)]
pub mod pending;
// Off Unix Install now's rules (`install_now`) aren't used yet.
#[cfg_attr(not(unix), allow(dead_code))]
pub mod policy;
#[cfg(unix)]
pub mod probation;
// Every rollback path's scrub of the store it restores: Unix and Windows.
pub mod restore_scrub;
#[cfg(unix)]
pub mod rollback_cache;
// The way update traffic leaves: Unix and Windows.
pub mod route;
#[cfg(unix)]
pub mod supervisor;
#[cfg(unix)]
pub mod testing;
pub mod trust_file;
pub mod unavailable;
pub mod window;
// Compiled and tested everywhere; started only on Windows.
#[cfg_attr(not(windows), allow(dead_code))]
pub mod windows;

#[cfg(unix)]
use lodestar_update::semver::Version;
#[cfg(unix)]
use lodestar_update::{Embedded, PublicKey};

/// This build's version (`LODESTAR_BUILD_VERSION`), or the debug-only
/// pretend one.
#[cfg(unix)]
pub fn build_version() -> Version {
    testing::version()
        .and_then(layout::parse_version)
        .or_else(|| Version::parse(env!("LODESTAR_BUILD_VERSION")).ok())
        .unwrap_or_else(|| Version::new(0, 0, 0))
}

/// When this build was made (`LODESTAR_BUILD_DATE`: the commit's time or
/// `SOURCE_DATE_EPOCH`, never the time of the build); 0 when unknown.
pub fn build_date() -> u64 {
    env!("LODESTAR_BUILD_DATE").parse().unwrap_or(0)
}

/// This build's embedded keys, made at [`build_date`].
pub fn built_root() -> Result<lodestar_update::Embedded, lodestar_update::Error> {
    Ok(lodestar_update::Embedded::builtin()?.built_at(build_date()))
}

/// Whether a build on channel `build` (`LODESTAR_BUILD_CHANNEL`) is
/// listed by `channel`'s manifests: stable releases are published to
/// Stable and Beta, beta and nightly builds to their own channel only.
pub fn listed_by(build: &str, channel: lodestar_update::Channel) -> bool {
    use lodestar_update::Channel;
    matches!(
        (build, channel),
        ("stable", Channel::Stable | Channel::Beta)
            | ("beta", Channel::Beta)
            | ("nightly", Channel::Nightly)
    )
}

/// `embedded` for a check of `channel` by a build on channel `build`
/// (`LODESTAR_BUILD_CHANNEL`): its build time counts only where that
/// channel's manifests list the build (one on another channel may be newer
/// than every one of them).
pub fn floor_for_build(
    build: &str,
    embedded: lodestar_update::Embedded,
    channel: lodestar_update::Channel,
) -> lodestar_update::Embedded {
    if listed_by(build, channel) {
        embedded
    } else {
        embedded.built_at(0)
    }
}

/// The keys overlays are verified with: the embedded ones, or the
/// debug-only test root.
#[cfg(unix)]
pub fn trust_root() -> Result<Embedded, lodestar_update::Error> {
    let Some(t) = testing::trust_root() else {
        return built_root();
    };
    let key = |k: &Option<String>| k.as_deref().map(PublicKey::from_base64).transpose();
    Ok(Embedded {
        recovery: PublicKey::from_base64(&t.recovery)?,
        release: key(&t.release)?,
        nightly: key(&t.nightly)?,
        freshness: key(&t.freshness)?,
        statements: t.statements.clone(),
        built: t.built,
    })
}

/// The update engine as the server starts it: what `/updates` answers
/// with, `/system`'s Updates row, and the scheduler to stop.
pub struct Started {
    pub api: std::sync::Arc<dyn lodestar_api::updates::UpdatesApi>,
    pub row: Option<crate::system::UpdatesRow>,
    pub task: Option<(
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<()>,
    )>,
}

/// Starts the engine, except for a fixture (served offline: nothing is
/// checked). A fixture of the `updates-on` variant answers from a fixed
/// sample instead, which builds no client and holds no key
/// ([`crate::fixture::updates`]). On Windows it's the [`windows::check`] notifier, which
/// installs nothing yet. `busy` names what keeps an install waiting (a
/// rebuild under way).
pub fn start(
    config: &crate::config::Config,
    settings: &crate::settings::Registry,
    events: &std::sync::Arc<lodestar_api::events::EventHub>,
    busy: Box<dyn Fn() -> Option<&'static str> + Send + Sync>,
) -> Started {
    // The build's own version: a nightly keeps its suffix.
    let version = env!("LODESTAR_BUILD_VERSION").to_string();
    let unavailable = |why: lodestar_api::updates::UpdatesUnavailable| Started {
        api: std::sync::Arc::new(unavailable::Unavailable {
            why,
            version: version.clone(),
        }),
        row: None,
        task: None,
    };
    if crate::fixture::active() {
        if let Some(anchor) = crate::fixture::updates_on() {
            let sample = std::sync::Arc::new(crate::fixture::updates::Sample::new(
                version.clone(),
                anchor,
                settings.subscribe(),
            ));
            let row = sample.clone();
            return Started {
                api: sample,
                row: Some(std::sync::Arc::new(move || row.summary())),
                task: None,
            };
        }
        return unavailable(lodestar_api::updates::UpdatesUnavailable::Fixture);
    }
    #[cfg(windows)]
    {
        use self::windows::check as win;
        let _ = busy;
        let Reach { fetch, download } = reach(config);
        let ctx = win::Context {
            data_dir: config.data_dir.clone(),
            running: lodestar_update::semver::Version::parse(&version)
                .unwrap_or_else(|_| lodestar_update::semver::Version::new(0, 0, 0)),
            repository: env!("CARGO_PKG_REPOSITORY").to_string(),
            dev: crate::system::info::channel() == lodestar_api::system::Channel::Dev,
            kind: win::detect(&win::signals(&config.data_dir)),
            target: lodestar_update::Target::from_triple(env!("LODESTAR_BUILD_TARGET")),
            db: config.db_path(),
            build_channel: env!("LODESTAR_BUILD_CHANNEL").to_string(),
            channel_moved: settings.channel_moved().is_some(),
            checked_data: crate::windows::service::same_dir(
                &config.data_dir,
                &crate::windows::service::default_data_dir(std::env::var("ProgramData").ok()),
            ),
        };
        let notifier = win::Notifier::new(
            ctx,
            settings.subscribe(),
            events.clone(),
            std::sync::Arc::new(fetch),
            download,
        );
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let task = notifier.spawn(stopped);
        let row_notifier = notifier.clone();
        let row: crate::system::UpdatesRow = std::sync::Arc::new(move || row_notifier.summary());
        Started {
            api: std::sync::Arc::new(notifier),
            row: Some(row),
            task: Some((stop, task)),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (config, settings, events, busy);
        unavailable(lodestar_api::updates::UpdatesUnavailable::WindowsHelper)
    }
    #[cfg(unix)]
    {
        let Reach {
            fetch,
            download: source,
        } = reach(config);
        let child = probation::current();
        let hint = child.and_then(|c| c.hint.as_ref());
        let running = child
            .and_then(|c| layout::parse_version(&c.version))
            .unwrap_or_else(build_version);
        let ctx = engine::Context {
            data_dir: config.data_dir.clone(),
            running,
            image: hint
                .and_then(|h| layout::parse_version(&h.image_version))
                .unwrap_or_else(build_version),
            supervised: child.is_some_and(|c| c.supervised),
            notices: hint.map(|h| h.notices.clone()).unwrap_or_default(),
            build_channel: env!("LODESTAR_BUILD_CHANNEL").to_string(),
            // Read when this process is the supervised child the hint names.
            image_schema: hint
                .filter(|_| child.is_some_and(|c| c.supervised))
                .and_then(|h| {
                    control::image_schema(
                        std::env::var(control::SCHEMA_ENV).ok().as_deref(),
                        &h.run_id,
                    )
                }),
            repository: env!("CARGO_PKG_REPOSITORY").to_string(),
            db: config.db_path(),
            dev: crate::system::info::channel() == lodestar_api::system::Channel::Dev,
            channel_moved: settings.channel_moved().is_some(),
        };
        let engine = engine::Engine::new(
            ctx,
            settings.subscribe(),
            events.clone(),
            std::sync::Arc::new(fetch),
            engine::Installer::new(std::sync::Arc::new(source), busy),
        );
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let task = engine.spawn(stopped);
        let row_engine = engine.clone();
        let row: crate::system::UpdatesRow = std::sync::Arc::new(move || row_engine.summary());
        Started {
            api: std::sync::Arc::new(engine),
            row: Some(row),
            task: Some((stop, task)),
        }
    }
}

/// How the updater reaches the release server, through the update route
/// the configuration sets (§12.2): the signed check, and the download (the
/// Linux engine's, the Windows installer's).
struct Reach {
    fetch: check::Guarded,
    download: download::Guarded,
}

fn reach(config: &crate::config::Config) -> Reach {
    let route = route::UpdateRoute::from_config(config.dht.crawl_interface());
    Reach {
        fetch: check::Guarded::new(route.clone()),
        download: download::Guarded::new(route),
    }
}

#[cfg(test)]
mod tests {
    use lodestar_update::Channel;

    use super::*;

    /// A configured crawl interface is the route of the check and of the
    /// download; with none, both take the system's.
    #[test]
    fn the_configured_interface_is_the_updaters_route() {
        let mut config = crate::config::Config::default();
        config.dht.interface = Some("wg0".into());
        let set = reach(&config);
        assert_eq!(format!("{:?}", set.fetch.route()), r#"Interface("wg0")"#);
        assert_eq!(format!("{:?}", set.download.route()), r#"Interface("wg0")"#);
        config.dht.interface = None;
        let none = reach(&config);
        assert!(none.fetch.route().is_direct());
        assert!(none.download.route().is_direct());
    }

    /// A stable build is listed by Stable and Beta, a beta or nightly
    /// build by its own channel, a development build by none; only there
    /// does its build time count.
    #[test]
    fn a_build_time_counts_only_where_its_channel_lists_it() {
        let listed = |b| {
            Channel::ALL
                .into_iter()
                .filter(|c| listed_by(b, *c))
                .collect::<Vec<_>>()
        };
        assert_eq!(listed("stable"), [Channel::Stable, Channel::Beta]);
        assert_eq!(listed("beta"), [Channel::Beta]);
        assert_eq!(listed("nightly"), [Channel::Nightly]);
        assert!(listed("dev").is_empty());
        let e = lodestar_update::testing::TestTrust::default()
            .embedded(vec![])
            .built_at(100);
        for build in ["stable", "beta", "nightly", "dev"] {
            let kept = Channel::ALL
                .into_iter()
                .filter(|c| floor_for_build(build, e.clone(), *c).built == 100)
                .collect::<Vec<_>>();
            assert_eq!(kept, listed(build), "{build}");
        }
    }
}
