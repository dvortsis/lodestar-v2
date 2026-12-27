//! What a running plugin reports about its own polls, for the source's
//! health (SRC-06): the worst state of its limiter, the last answer's
//! class, the last poll's time, the last parse's summary and the last
//! failure. Nothing here holds a URL, a status line, a body, a key or a
//! unit's text: only counts, times and fixed codes.

use std::sync::{Arc, Mutex};

use lodestar_integrations::net::ListenerRefusal;
use tokio::time::Instant;

use crate::http::{Client, HostState, HttpError, Response, StatusClass};
use crate::plugin::unix_now;

/// Why a poll failed, as a fixed code (SRC-06). The API shows the code,
/// and the Sources screen words it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// An answer other than the one asked for: a 3xx, 4xx or 5xx.
    HttpStatus,
    /// The source blocked us (401, 403, or a `Retry-After`), so nothing
    /// was sent.
    Blocked,
    /// No answer: the connection failed, was reset or timed out.
    Transport,
    /// The plugin's egress is down or not set up, so nothing was sent.
    Egress,
    /// A page came back, but every item on it was skipped (no key, a bad
    /// key, a field over a cap).
    NoItems,
    /// A 200 came back that isn't a feed: the parser stopped with nothing
    /// read (an HTML challenge or login page, a body cut short).
    NotAFeed,
    /// The service answered with an API error (a Torznab error code).
    ApiError,
    /// Nothing was sent: the plugin isn't set up to reach the source yet
    /// (an address it can't use, a companion that isn't ready).
    Setup,
    /// Nothing was sent: another account on this computer, or a companion
    /// Lodestar runs, listens at the source's address. A person can approve
    /// it.
    ListenerUntrusted,
    /// Nothing was sent: who listens at the source's address on this
    /// computer can't be told.
    ListenerUnverified,
    /// A poll time or a plugin's own cap couldn't be saved, so a restart
    /// may poll early. Shown while any such save is still failing.
    StateUnsaved,
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            Failure::HttpStatus => "http_status",
            Failure::Blocked => "blocked",
            Failure::Transport => "transport",
            Failure::Egress => "egress",
            Failure::NoItems => "no_items",
            Failure::NotAFeed => "not_a_feed",
            Failure::ApiError => "api_error",
            Failure::Setup => "setup",
            Failure::ListenerUntrusted => ListenerRefusal::Untrusted.code(),
            Failure::ListenerUnverified => ListenerRefusal::Unverified.code(),
            Failure::StateUnsaved => "state_unsaved",
        }
    }

    fn listener(why: ListenerRefusal) -> Failure {
        match why {
            ListenerRefusal::Untrusted => Failure::ListenerUntrusted,
            ListenerRefusal::Unverified => Failure::ListenerUnverified,
        }
    }

    /// Why `result` isn't a usable page: `None` for a 200.
    pub fn of(result: &Result<Response, HttpError>) -> Option<Failure> {
        match result {
            Ok(res) if res.status == 200 => None,
            Ok(_) => Some(Failure::HttpStatus),
            Err(HttpError::Blocked { .. }) => Some(Failure::Blocked),
            Err(HttpError::Transport(_)) => Some(Failure::Transport),
            Err(HttpError::BadUrl | HttpError::NotReady(_)) => Some(Failure::Setup),
            Err(HttpError::Listener(why)) => Some(Failure::listener(*why)),
            Err(_) => Some(Failure::Egress),
        }
    }
}

/// One parse, as reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parsed {
    /// Unix seconds.
    pub at: i64,
    pub kept: u32,
    pub skipped: u32,
    /// Why the parse ended early, as the parser's fixed code; `None` when
    /// it read the whole page.
    pub stop: Option<&'static str>,
}

#[derive(Debug, Default)]
struct Reported {
    parsed: Option<Parsed>,
    failure: Option<Failure>,
}

/// Where a plugin reports its polls. Cheap to clone; clones share it.
#[derive(Debug, Clone, Default)]
pub struct Report(Arc<Mutex<Reported>>);

impl Report {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reported> {
        // Every update is a single assignment.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A page was parsed. Clears the last failure, unless it kept nothing
    /// and either skipped every item ([`Failure::NoItems`]) or stopped
    /// early ([`Failure::NotAFeed`]: an HTML challenge or login page, a
    /// body cut short). A whole, empty feed is no failure.
    pub fn parsed(&self, kept: u32, skipped: u32, stop: Option<&'static str>) {
        let mut r = self.lock();
        r.parsed = Some(Parsed {
            at: unix_now(),
            kept,
            skipped,
            stop,
        });
        r.failure = match (kept, skipped, stop) {
            (0, 1.., _) => Some(Failure::NoItems),
            (0, 0, Some(_)) => Some(Failure::NotAFeed),
            _ => None,
        };
    }

    /// A poll failed.
    pub fn failed(&self, why: Failure) {
        self.lock().failure = Some(why);
    }

    /// What a request the client sent came to, told by the client itself,
    /// so a plugin that reports nothing still says why its listener is
    /// refused. A refusal is the failure at once. It's over once a request
    /// is answered, whatever the answer, or fails without one (nobody
    /// listens there now). Any other failure is the plugin's to report.
    pub(crate) fn heard(&self, failed: Option<&HttpError>) {
        let mut r = self.lock();
        match failed {
            Some(HttpError::Listener(why)) => r.failure = Some(Failure::listener(*why)),
            None | Some(HttpError::Transport(_)) => {
                if matches!(
                    r.failure,
                    Some(Failure::ListenerUntrusted | Failure::ListenerUnverified)
                ) {
                    r.failure = None;
                }
            }
            Some(_) => {}
        }
    }

    /// A poll's answer: a failure when it isn't a 200. `true` for a 200.
    pub fn answered(&self, result: &Result<Response, HttpError>) -> bool {
        match Failure::of(result) {
            None => true,
            Some(f) => {
                self.failed(f);
                false
            }
        }
    }
}

/// A limiter's worst state, in wall-clock time. `all`: every host, or
/// every polled unit, is held; `false` when only some are and the rest
/// are still asked ([`HostLimiter::worst`](crate::http::HostLimiter::worst)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    Ready,
    /// Backing off after failures until this unix second.
    BackingOff {
        until: i64,
        all: bool,
    },
    /// Blocked by the source, or holding for its own limits (a quota, a
    /// `Retry-After`), until this unix second.
    Blocked {
        until: i64,
        all: bool,
    },
}

/// A plugin's health as it runs (SRC-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginHealth {
    pub pacing: Pacing,
    pub last_status: Option<StatusClass>,
    /// Unix seconds.
    pub last_poll: Option<i64>,
    pub last_parse: Option<Parsed>,
    pub last_failure: Option<Failure>,
}

impl PluginHealth {
    /// A plugin that hasn't reported anything.
    pub const NONE: PluginHealth = PluginHealth {
        pacing: Pacing::Ready,
        last_status: None,
        last_poll: None,
        last_parse: None,
        last_failure: None,
    };
}

/// What the host keeps of a plugin's kit to read its health: its client,
/// which holds the limiter and the [`Report`] ([`Client::report`]).
#[derive(Debug, Clone)]
pub struct Probe {
    pub(crate) http: Client,
}

impl Probe {
    pub fn new(http: Client) -> Probe {
        Probe { http }
    }

    /// The plugin's health now.
    pub fn health(&self) -> PluginHealth {
        let (now, wall) = (Instant::now(), unix_now());
        let at = |until: Instant| {
            let left = until.saturating_duration_since(now).as_secs();
            wall.saturating_add(i64::try_from(left).unwrap_or(i64::MAX))
        };
        let pacing = match self.http.limiter().worst(now) {
            (HostState::Ready, _) => Pacing::Ready,
            (HostState::BackingOff { until, .. }, all) => Pacing::BackingOff {
                until: at(until),
                all,
            },
            (HostState::Blocked { until }, all) => Pacing::Blocked {
                until: at(until),
                all,
            },
        };
        let r = self.http.report().lock();
        // A poll's own failure first; else a save still failing.
        let last_failure = r
            .failure
            .or((self.http.unsaved() > 0).then_some(Failure::StateUnsaved));
        PluginHealth {
            pacing,
            last_status: self.http.limiter().last_status(),
            last_poll: self.http.last_poll(),
            last_parse: r.parsed,
            last_failure,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::http::{HostLimiter, NoEgress};
    use crate::manifest::{Backoff, HostRate, Limits};

    fn client() -> Client {
        let limits = Limits {
            poll_interval: Duration::from_secs(60),
            per_host: HostRate {
                interval: Duration::ZERO,
                burst: 1,
            },
            max_full_scrapes_per_day: 1,
            backoff: Backoff {
                base: Duration::from_secs(60),
                max: Duration::from_secs(3600),
            },
        };
        Client::new(Arc::new(NoEgress), HostLimiter::with_seed(limits, 7))
    }

    fn answer(status: u16) -> Result<Response, HttpError> {
        Ok(Response {
            status,
            headers: vec![],
            body: vec![],
        })
    }

    #[test]
    fn a_page_whose_every_item_was_skipped_is_a_failure() {
        let c = client();
        c.report().parsed(0, 5, Some("items"));
        let h = Probe::new(c.clone()).health();
        assert_eq!(h.last_failure, Some(Failure::NoItems));
        let p = h.last_parse.unwrap();
        assert_eq!((p.kept, p.skipped, p.stop), (0, 5, Some("items")));
        // Nothing read and the parse stopped: not a feed.
        c.report().parsed(0, 0, Some("doctype"));
        assert_eq!(
            Probe::new(c.clone()).health().last_failure,
            Some(Failure::NotAFeed)
        );
        // A whole feed with nothing in it is no failure.
        c.report().parsed(0, 0, None);
        assert_eq!(Probe::new(c.clone()).health().last_failure, None);
        // A page with something kept clears it.
        c.report().parsed(3, 5, None);
        assert_eq!(Probe::new(c).health().last_failure, None);
    }

    #[test]
    fn each_failed_answer_has_its_code() {
        let r = Report::default();
        for (result, code) in [
            (answer(503), "http_status"),
            (answer(301), "http_status"),
            (
                Err(HttpError::Blocked {
                    until: Instant::now(),
                }),
                "blocked",
            ),
            (Err(HttpError::Transport("reset".into())), "transport"),
            (Err(HttpError::NoEgress), "egress"),
        ] {
            assert!(!r.answered(&result));
            assert_eq!(r.lock().failure.map(Failure::as_str), Some(code));
        }
        assert!(r.answered(&answer(200)));
    }

    #[test]
    fn a_refused_listener_is_the_failure_until_a_request_gets_through() {
        let c = client();
        let failure = || Probe::new(c.clone()).health().last_failure;
        for (why, code) in [
            (ListenerRefusal::Untrusted, "listener_untrusted"),
            (ListenerRefusal::Unverified, "listener_unverified"),
        ] {
            let refused = HttpError::Listener(why);
            c.report().heard(Some(&refused));
            assert_eq!(failure().map(Failure::as_str), Some(code));
            assert!(!c.report().answered(&Err(refused)));
            assert_eq!(failure().map(Failure::as_str), Some(code));
            // Something else that sent nothing says nothing about it.
            c.report().heard(Some(&HttpError::NoEgress));
            assert_eq!(failure().map(Failure::as_str), Some(code));
            // An answer, or nobody there any more, ends it.
            c.report().heard(None);
            assert_eq!(failure(), None);
        }
        c.report()
            .heard(Some(&HttpError::Listener(ListenerRefusal::Untrusted)));
        c.report()
            .heard(Some(&HttpError::Transport("refused".into())));
        assert_eq!(failure(), None);
        // Another failure isn't an answer's to clear.
        c.report().failed(Failure::ApiError);
        c.report().heard(None);
        assert_eq!(failure(), Some(Failure::ApiError));
    }

    #[tokio::test(start_paused = true)]
    async fn a_403_shows_blocked_until_its_end_in_wall_clock_time() {
        let c = client();
        let now = Instant::now();
        c.limiter().record("h.test", &answer(403), now);
        let h = Probe::new(c).health();
        let Pacing::Blocked { until, all: true } = h.pacing else {
            panic!("{h:?}");
        };
        // The back-off ceiling (an hour) from now, give or take a second.
        let expect = unix_now() + 3600;
        assert!((until - expect).abs() <= 1, "{until} {expect}");
        assert_eq!(h.last_status, Some(StatusClass::S4xx));
    }

    #[tokio::test(start_paused = true)]
    async fn a_5xx_shows_backing_off_and_a_block_wins_over_it() {
        let c = client();
        let now = Instant::now();
        c.limiter().record("a.test", &answer(503), now);
        let probe = Probe::new(c.clone());
        assert!(matches!(probe.health().pacing, Pacing::BackingOff { .. }));
        assert_eq!(probe.health().last_status, Some(StatusClass::S5xx));
        // One of two hosts held: only some. (A host is tracked once it's
        // asked: its token taken.)
        c.limiter().try_acquire("b.test", now).unwrap();
        c.limiter().record("b.test", &answer(200), now);
        assert!(matches!(
            probe.health().pacing,
            Pacing::BackingOff { all: false, .. }
        ));
        c.limiter().record("b.test", &answer(401), now);
        assert!(matches!(
            probe.health().pacing,
            Pacing::Blocked { all: true, .. }
        ));
        // Both over: ready again.
        tokio::time::advance(Duration::from_secs(2 * 3600)).await;
        assert_eq!(probe.health().pacing, Pacing::Ready);
    }

    #[tokio::test(start_paused = true)]
    async fn one_indexer_rate_limited_of_two_is_a_partial_hold() {
        let c = client();
        let now = Instant::now();
        let limited = Ok(Response {
            status: 429,
            headers: vec![("Retry-After".into(), "600".into())],
            body: vec![],
        });
        c.limiter()
            .record_poll("m.test", "indexer/1", &limited, now);
        c.limiter()
            .record_poll("m.test", "indexer/2", &answer(200), now);
        let h = Probe::new(c.clone()).health();
        assert!(
            matches!(h.pacing, Pacing::Blocked { all: false, .. }),
            "{h:?}"
        );
        // Both: all of it.
        c.limiter()
            .record_poll("m.test", "indexer/2", &limited, now);
        let h = Probe::new(c).health();
        assert!(
            matches!(h.pacing, Pacing::Blocked { all: true, .. }),
            "{h:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_transport_failure_is_its_own_class_and_a_block_never_sent_none() {
        let c = client();
        let now = Instant::now();
        c.limiter()
            .record("a.test", &Err(HttpError::Transport("x".into())), now);
        assert_eq!(c.limiter().last_status(), Some(StatusClass::Transport));
        c.limiter().record("a.test", &Err(HttpError::NoEgress), now);
        assert_eq!(c.limiter().last_status(), Some(StatusClass::Transport));
    }

    #[test]
    fn a_save_still_failing_shows_as_state_unsaved() {
        let c = client().with_state(Arc::new(crate::state::MemoryState::new()));
        let probe = Probe::new(c.clone());
        assert_eq!(probe.health().last_failure, None);
        c.note_saved("poll#0", false);
        assert_eq!(probe.health().last_failure, Some(Failure::StateUnsaved));
        // A poll's own failure comes first.
        probe.http.report().failed(Failure::Transport);
        assert_eq!(probe.health().last_failure, Some(Failure::Transport));
        // Once the save lands, it's gone.
        probe.http.report().parsed(1, 0, None);
        c.note_saved("poll#0", true);
        assert_eq!(probe.health().last_failure, None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_poll_is_the_grant_in_unix_seconds() {
        let c = client();
        assert_eq!(c.last_poll(), None);
        let _ = c.poll("feed", &crate::Request::get("http://h.test/")).await;
        let at = c.last_poll().unwrap();
        assert!((at - unix_now()).abs() <= 1);
    }
}
