//! Listeners on this computer approved for an integration's port
//! (X-sec-S6-18b): what `POST /settings/test` names on a
//! `listener_untrusted` refusal, and what `POST /settings/listener/approve`
//! approves.
//!
//! - **For** a download client, the Torznab endpoint, or the indexer
//!   manager (Prowlarr or Jackett) the source of that kind polls
//!   (X-source-says-listener).
//! - **Naming:** a test of a download client or Torznab endpoint whose
//!   address is on this computer, refused as `listener_untrusted`, names
//!   the one listener there that isn't trusted (`lodestar_companions::
//!   loopback::judge`). The source has no test: its own last check refused
//!   the same way names it, on request (`POST /sources/{id}/listener`), at
//!   its saved address. The port is then one an approval takes, for
//!   [`NAMED_FOR`].
//! - **Approving:** the port is read again, and the listener approved
//!   only while it's the one named and the only one there that isn't
//!   trusted. One that can't be told is never approved.
//! - **Where approvals go:** into the approvals every guarded client's
//!   peer check reads (`lodestar_companions::loopback::Approved`, shared
//!   with the companion manager), per port. An approval by account is kept
//!   in the settings row `integrations.listener.<port>` and read back at
//!   start, after the companion manager's guided path reads back its own,
//!   only for a port a saved download client, the Torznab endpoint or the
//!   source's saved address names and the guided path holds no other
//!   approval for. One by program
//!   (Windows) lasts for that run of the program and isn't kept.
//! - **Taking back:** on request, and when the integrations settings or
//!   the source's are saved, or the source is purged, and none of them
//!   names the port any more. Only an approval made here is taken back; one the companion
//!   manager's guided path made for a port is its own. When the guided path
//!   approves a port or takes its approval back, it removes the port's row
//!   here in its own write, then puts its change in force through
//!   [`Listeners::release`], which drops the approval made here for the
//!   port as one change with the approvals here.
//!
//! Every function here blocks: the routes call it off the async runtime.

use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_api::dto::companions_guided::CompanionListener;
use lodestar_api::settings::ListenerRefusal;
use lodestar_companions::guided::StoredListener;
use lodestar_companions::loopback::{self, Account, Approved, Listener, Listening, Verdict};
use lodestar_sources_plugins::prowlarr;
use lodestar_store::{SourceSetting, Store};
use reqwest::Url;

use super::integrations::Integrations;

/// How long after a test names a listener its port can be approved.
pub(crate) const NAMED_FOR: Duration = Duration::from_secs(10 * 60);

/// The settings rows that keep approvals by account.
const ROW_PREFIX: &str = "integrations.listener.";

/// The settings row that keeps the approval by account for `port`.
pub(crate) fn row_key(port: u16) -> String {
    format!("{ROW_PREFIX}{port}")
}

/// Who listens on a port.
type ReadListening = Arc<dyn Fn(u16) -> Option<Listening> + Send + Sync>;
/// This computer's interface addresses (`None`: they can't be read).
type ReadHost = Arc<dyn Fn() -> Option<Vec<IpAddr>> + Send + Sync>;
/// A host name's addresses.
type ReadNames = Arc<dyn Fn(&str, u16) -> Vec<IpAddr> + Send + Sync>;

/// The approvals made for integrations' ports, and what a test named.
pub(crate) struct Listeners {
    approved: Arc<Approved>,
    store: Arc<Mutex<Store>>,
    /// Each port a test named lately: when, and the addresses on this
    /// computer it was judged at.
    named: Mutex<HashMap<u16, (Instant, Vec<IpAddr>)>>,
    /// The approvals made here, by port.
    ours: Mutex<HashMap<u16, Listener>>,
    /// Held across a change's store write and its state change, so the
    /// kept rows and the approvals in force agree.
    changing: Mutex<()>,
    listening: ReadListening,
    host: ReadHost,
    names: ReadNames,
}

impl std::fmt::Debug for Listeners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listeners").finish_non_exhaustive()
    }
}

/// The ports an approval is kept for: each download client's address, the
/// Torznab endpoint's, and `source`'s, the indexer manager's saved settings
/// ([`source_config`]).
pub(crate) fn saved_ports(s: &Integrations, source: Option<&str>) -> Vec<u16> {
    // As a start would build it: settings it refuses name no address.
    let source = source.and_then(|json| prowlarr::Config::from_json(json).ok());
    let mut ports: Vec<u16> = s
        .clients
        .iter()
        .map(|c| c.url.as_str())
        .chain(std::iter::once(s.torznab_url.as_str()))
        .chain(source.as_ref().map(|c| c.address()))
        .filter_map(|u| Url::parse(u).ok()?.port_or_known_default())
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// The indexer manager source's saved settings; `None` when none are saved
/// or it was purged.
pub(crate) fn source_config(store: &Store) -> Result<Option<String>, lodestar_store::Error> {
    store.source_setting(prowlarr::ID, SourceSetting::Config)
}

/// The approval an integrations row keeps, when it counts at a start: by
/// account, under its own port's key, for a port in `saved`, and with no
/// other approval in force there already.
fn kept(key: &str, row: &str, saved: &[u16], approved: &Approved) -> Option<(u16, Listener)> {
    StoredListener::from_row(row)
        .and_then(|s| s.listener())
        .filter(|(port, l)| {
            saved.contains(port)
                && key == row_key(*port)
                && matches!(l, Listener::Account(_))
                && approved.get(*port).is_none_or(|g| &g == l)
        })
}

/// The approvals by account in force after a start of the server over
/// `store`, by port: the companions' (`companions`), then the ones kept for
/// the ports `saved` names. For a command that runs outside the server.
pub(crate) fn saved_approvals(
    store: &Store,
    companions: Vec<(u16, Listener)>,
    saved: &[u16],
) -> Approved {
    let approved = Approved::new();
    for (port, l) in companions {
        approved.set(port, l);
    }
    for (key, row) in store.settings_with_prefix(ROW_PREFIX).unwrap_or_default() {
        if let Some((port, l)) = kept(&key, &row, saved, &approved) {
            approved.set(port, l);
        }
    }
    approved
}

/// The system's answers for `host`.
fn system_names(host: &str, port: u16) -> Vec<IpAddr> {
    (host, port)
        .to_socket_addrs()
        .map(|a| a.map(|s| s.ip()).collect())
        .unwrap_or_default()
}

impl Listeners {
    /// Over `approved`, keeping rows in `store`, reading the system.
    pub(crate) fn new(approved: Arc<Approved>, store: Arc<Mutex<Store>>) -> Listeners {
        Listeners {
            approved,
            store,
            named: Mutex::default(),
            ours: Mutex::default(),
            changing: Mutex::default(),
            listening: Arc::new(loopback::listening),
            host: Arc::new(loopback::host_addresses),
            names: Arc::new(system_names),
        }
    }

    /// The same, reading who listens, the interfaces and names from these
    /// (tests).
    #[cfg(test)]
    pub(crate) fn reading(
        mut self,
        listening: impl Fn(u16) -> Option<Listening> + Send + Sync + 'static,
        host: impl Fn() -> Option<Vec<IpAddr>> + Send + Sync + 'static,
        names: impl Fn(&str, u16) -> Vec<IpAddr> + Send + Sync + 'static,
    ) -> Listeners {
        self.listening = Arc::new(listening);
        self.host = Arc::new(host);
        self.names = Arc::new(names);
        self
    }

    /// The ports an approval is kept for now, under `s`; `None` when the
    /// source's settings can't be read, so nothing is taken back for that.
    pub(crate) fn ports(&self, s: &Integrations) -> Option<Vec<u16>> {
        let source = source_config(&lock(&self.store)).ok()?;
        Some(saved_ports(s, source.as_deref()))
    }

    /// The addresses on this computer `url` reaches, and its port.
    fn here(&self, url: &str) -> Option<(u16, Vec<IpAddr>)> {
        let url = Url::parse(url).ok()?;
        let port = url.port_or_known_default()?;
        let host = url.host_str()?;
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        // IPv4-mapped forms are judged as the IPv4 address they carry.
        let addrs: Vec<IpAddr> = match literal.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => (self.names)(host, port),
        }
        .into_iter()
        .map(|ip| ip.to_canonical())
        .collect();
        let on = (self.host)();
        let here: Vec<IpAddr> = addrs
            .into_iter()
            .filter(|ip| match &on {
                Some(on) => loopback::is_local(*ip, on),
                // Interfaces that can't be read: any address that isn't
                // public may be this computer's.
                None => {
                    use lodestar_integrations::net::{AddrClass, classify};
                    loopback::is_loopback(*ip) || classify(ip.to_canonical()) != AddrClass::Public
                }
            })
            .collect();
        (!here.is_empty()).then_some((port, here))
    }

    /// The one listener at `port` on `addrs` that isn't trusted, as
    /// [`loopback::judge`] reads it; `Err` with why there isn't one.
    fn one_untrusted(&self, port: u16, addrs: &[IpAddr]) -> Result<Listener, ListenerRefusal> {
        let seen = (self.listening)(port);
        let approved = self.approved.get(port);
        let mut found: Option<Listener> = None;
        for at in addrs {
            match loopback::judge(seen.as_ref(), *at, approved.as_ref()) {
                Verdict::Trusted | Verdict::Nobody => {}
                Verdict::Unverified => return Err(ListenerRefusal::Unverified),
                Verdict::Untrusted(None) => return Err(ListenerRefusal::Changed),
                Verdict::Untrusted(Some(l)) => match &found {
                    Some(f) if f != &l => return Err(ListenerRefusal::Changed),
                    _ => found = Some(l),
                },
            }
        }
        found.ok_or(ListenerRefusal::Changed)
    }

    /// After a test of `url` refused as `listener_untrusted`: the listener
    /// to name, recording its port as named.
    pub(crate) fn named(&self, url: &str) -> Option<CompanionListener> {
        let (port, addrs) = self.here(url)?;
        let l = self.one_untrusted(port, &addrs).ok()?;
        lock(&self.named).insert(port, (Instant::now(), addrs));
        Some(shown(port, &l))
    }

    /// Approves the listener `id` for `port`, when a test named it lately
    /// and it's the one there.
    pub(crate) fn approve(
        &self,
        port: u16,
        id: &str,
    ) -> Result<CompanionListener, ListenerRefusal> {
        let _changing = lock(&self.changing);
        let addrs = match lock(&self.named).get(&port) {
            Some((at, addrs)) if at.elapsed() < NAMED_FOR => addrs.clone(),
            _ => return Err(ListenerRefusal::NotNamed),
        };
        let l = self.one_untrusted(port, &addrs)?;
        let asked = Listener::parse(l.kind(), id).ok_or(ListenerRefusal::BadId)?;
        if asked != l {
            return Err(ListenerRefusal::Changed);
        }
        // One approval a port: an account's row holds it across starts; a
        // program's approval keeps no row, so any row for the port goes.
        let key = row_key(port);
        let kept = match &l {
            Listener::Account(_) => {
                let row = StoredListener::of(port, &l).to_row();
                lock(&self.store).set_settings_text(&[(&key, &row)])
            }
            Listener::Program(_) => lock(&self.store).update_settings_text(&[], &[key.as_str()]),
        };
        kept.map_err(|_| ListenerRefusal::Unavailable)?;
        self.approved.set(port, l.clone());
        lock(&self.ours).insert(port, l.clone());
        lock(&self.named).remove(&port);
        Ok(shown(port, &l))
    }

    /// The approvals made here that are the ones in force.
    pub(crate) fn list(&self) -> Vec<CompanionListener> {
        let ours = lock(&self.ours).clone();
        let mut v: Vec<CompanionListener> = ours
            .iter()
            .filter(|(port, l)| self.approved.get(**port).as_ref() == Some(*l))
            .map(|(port, l)| shown(*port, l))
            .collect();
        v.sort_by_key(|l| l.port);
        v
    }

    /// Takes back the approval made here for `port`; whether there was one.
    pub(crate) fn remove(&self, port: u16) -> bool {
        let _changing = lock(&self.changing);
        let Some(l) = lock(&self.ours).remove(&port) else {
            return false;
        };
        if self.approved.get(port).as_ref() == Some(&l) {
            self.approved.clear(port);
        }
        let key = row_key(port);
        // A row that can't be removed here is set aside at the next start:
        // its port is read back only while a saved client names it.
        let _ = lock(&self.store).update_settings_text(&[], &[key.as_str()]);
        true
    }

    /// At start: the approvals kept for a port in `saved` are in force;
    /// rows for any other port are removed. A port the companion manager's
    /// guided path has an approval for keeps that one, and the row here is
    /// removed: a port has one approval.
    pub(crate) fn restore(&self, saved: &[u16]) {
        let rows = lock(&self.store)
            .settings_with_prefix(ROW_PREFIX)
            .unwrap_or_default();
        let mut stale = Vec::new();
        for (key, row) in rows {
            match kept(&key, &row, saved, &self.approved) {
                Some((port, l)) => {
                    self.approved.set(port, l.clone());
                    lock(&self.ours).insert(port, l);
                }
                None => stale.push(key),
            }
        }
        if !stale.is_empty() {
            let keys: Vec<&str> = stale.iter().map(String::as_str).collect();
            let _ = lock(&self.store).update_settings_text(&[], &keys);
        }
    }

    /// After the companion manager's guided path approved `next` for
    /// `port`, or took the port's approval back (`None`), as one change
    /// with the approvals here: the port's row goes, `next` is put in force
    /// (or the port cleared), and the approval made here for the port is
    /// dropped.
    pub(crate) fn release(&self, port: u16, next: Option<Listener>) {
        let _changing = lock(&self.changing);
        let key = row_key(port);
        // A row that can't be removed here is set aside at the next start:
        // the guided path removed it in its own write, and a port it holds
        // keeps its approval.
        let _ = lock(&self.store).update_settings_text(&[], &[key.as_str()]);
        match next {
            Some(l) => self.approved.set(port, l),
            None => self.approved.clear(port),
        }
        lock(&self.ours).remove(&port);
    }

    /// After the integrations settings or the source's change: an approval
    /// made here for a port none of them names is taken back.
    pub(crate) fn sweep(&self, saved: &[u16]) {
        let ports: Vec<u16> = lock(&self.ours).keys().copied().collect();
        for port in ports.into_iter().filter(|p| !saved.contains(p)) {
            self.remove(port);
        }
    }
}

/// A listener as the API shows it, with its account's name where the
/// system has one.
fn shown(port: u16, l: &Listener) -> CompanionListener {
    let (name, run) = match l {
        Listener::Account(a) => (account_name(a), None),
        Listener::Program(p) => (l.shown(), Some(p)),
    };
    CompanionListener {
        port,
        kind: l.kind().to_owned(),
        id: l.id(),
        name,
        pid: run.map(|p| p.pid),
        started: run.map(|p| p.started()),
        session: run.map(|p| p.session),
    }
}

fn account_name(a: &Account) -> Option<String> {
    loopback::account_name(a)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "listeners_tests.rs"]
mod tests;
