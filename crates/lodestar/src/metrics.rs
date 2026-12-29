//! Prometheus text exposition of the pipeline's counters (architecture
//! §12: metrics for every pipeline stage).

use std::fmt::Write;
use std::sync::atomic::Ordering;

use lodestar_dht::node::StatsSnapshot;
use lodestar_peer_wire::{FailureKind, FetchStats};
use lodestar_pipeline::Monitor;
use lodestar_pipeline::gate::{EXCLUDED, GateStats, LATENCY_BUCKETS, ORIGINS};
use lodestar_pipeline::health::{HealthHandle, trackers::Health};
use lodestar_sources::Loss;
use lodestar_store::HotColumns;

pub const FAILURE_KINDS: [(FailureKind, &str); 7] = [
    (FailureKind::Unreachable, "unreachable"),
    (FailureKind::TimedOut, "timed_out"),
    (FailureKind::Refused, "refused"),
    (FailureKind::EncryptionFailed, "encryption_failed"),
    (FailureKind::Invalid, "invalid"),
    (FailureKind::Oversize, "oversize"),
    (FailureKind::HashMismatch, "hash_mismatch"),
];

pub const LOSSES: [(Loss, &str); 10] = [
    (Loss::NoPeers, "no_peers"),
    (Loss::TimedOut, "timed_out"),
    (Loss::Refused, "refused"),
    (Loss::EncryptionFailed, "encryption_failed"),
    (Loss::Oversize, "oversize"),
    (Loss::Invalid, "invalid"),
    (Loss::Blocked, "blocked"),
    (Loss::Evicted, "evicted"),
    (Loss::GaveUp, "gave_up"),
    (Loss::Unreachable, "unreachable"),
];

struct Out(String);

impl Out {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP lodestar_{name} {help}");
        let _ = writeln!(self.0, "# TYPE lodestar_{name} {kind}");
    }

    fn value(&mut self, name: &str, labels: &str, v: impl std::fmt::Display) {
        if labels.is_empty() {
            let _ = writeln!(self.0, "lodestar_{name} {v}");
        } else {
            let _ = writeln!(self.0, "lodestar_{name}{{{labels}}} {v}");
        }
    }

    fn one(&mut self, name: &str, kind: &str, help: &str, v: impl std::fmt::Display) {
        self.family(name, kind, help);
        self.value(name, "", v);
    }
}

pub fn render(m: &Monitor, dht: Option<&StatsSnapshot>, fetch: &FetchStats) -> String {
    let mut o = Out(String::with_capacity(8192));
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);

    o.one(
        "start_time_seconds",
        "gauge",
        "Unix time the pipeline started.",
        m.started_at(),
    );
    // Absent, never 0, until the start-up count lands
    // (X-healthz-count-async).
    if let Some(torrents) = m.torrents() {
        o.one("torrents", "gauge", "Torrents stored.", torrents);
    }
    o.one(
        "floor_removals_kept_total",
        "counter",
        "Locked-floor entries a config file or a floor-marked list dropped, kept until \
         removed in the app (counted at each start and list refresh).",
        crate::floor::KEPT.load(Ordering::Relaxed),
    );

    o.family(
        "source_up",
        "gauge",
        "Whether each source plugin is running.",
    );
    for s in m.sources() {
        o.value(
            "source_up",
            &format!("source=\"{}\"", s.plugin),
            u8::from(s.running),
        );
    }
    o.family(
        "source_dropped_total",
        "counter",
        "Keys a source dropped because the pipeline was full.",
    );
    for s in m.sources() {
        o.value(
            "source_dropped_total",
            &format!("source=\"{}\"", s.plugin),
            s.dropped,
        );
    }

    render_egress(&mut o, &m.sources());
    render_vpn(&mut o, m.vpn().map(|g| &**g));

    let i = m.intake_stats();
    o.one(
        "intake_received_total",
        "counter",
        "Keys reported by sources.",
        get(&i.received),
    );
    o.one(
        "intake_known_total",
        "counter",
        "Keys the have-filter says are stored.",
        get(&i.known),
    );
    o.one(
        "intake_new_total",
        "counter",
        "Keys sent to the fetch pool.",
        get(&i.to_pool),
    );
    o.one(
        "intake_dropped_total",
        "counter",
        "Rediscoveries dropped while the writer was behind.",
        get(&i.dropped),
    );
    o.one(
        "intake_refused_total",
        "counter",
        "Keys refused before fetching: CS-1 hashes, tombstones and quarantine.",
        get(&i.refused),
    );

    verify_feed(&mut o, m);

    let p = m.pool_stats();
    o.one(
        "fetch_wanted_lookups",
        "gauge",
        "Peer lookups in flight for imports that want verified metadata: their share is an eighth of the DHT's lookup slots beside a busy crawl, and at most a quarter.",
        get(&p.wanted_lookups),
    );
    o.one(
        "fetch_wanted_lost_total",
        "counter",
        "Keys of imports that want verified metadata the pool gave up on.",
        get(&p.wanted_lost),
    );
    o.one(
        "fetch_pending",
        "gauge",
        "Keys queued or being fetched.",
        get(&p.pending),
    );
    o.one(
        "fetch_pending_peers",
        "gauge",
        "Peer addresses held by the keys queued or being fetched.",
        get(&p.pending_peers),
    );
    o.one(
        "fetch_active",
        "gauge",
        "Metadata fetches in progress.",
        get(&p.active),
    );
    o.one(
        "fetch_lookups",
        "gauge",
        "Peer lookups in flight.",
        get(&p.lookups),
    );
    o.one(
        "fetch_lookup_backlog",
        "gauge",
        "Keys waiting for a lookup slot.",
        get(&p.lookup_backlog),
    );
    o.one(
        "fetch_held_bytes",
        "gauge",
        "Bytes of finished fetches the pool holds for the consumer.",
        get(&p.held_bytes),
    );
    o.one(
        "fetch_held_full_total",
        "counter",
        "Times the byte budget or a waiting reservation stopped new fetches; \
         a result waiting for an output slot isn't counted.",
        get(&p.held_full),
    );
    o.one(
        "fetch_reserved_bytes",
        "gauge",
        "Bytes fetches in flight have reserved for their results.",
        get(&p.reserved_bytes),
    );
    o.one(
        "fetch_reserve_timeouts_total",
        "counter",
        "Fetches whose deadline ran out while they waited for a reservation.",
        get(&p.reserve_timeouts),
    );
    o.one(
        "fetch_late_room_timeouts_total",
        "counter",
        "Fetches that timed out after their room came late, not charged to the peer.",
        get(&p.late_waits),
    );
    for (name, value) in [
        ("fetch_finder_full_total", &p.finder_full),
        ("fetch_finder_closed_total", &p.finder_closed),
        ("fetch_lookup_unaccepted_total", &p.lookup_unaccepted),
        ("fetch_retry_unaccepted_total", &p.retry_unaccepted),
    ] {
        o.one(
            name,
            "counter",
            "Pool admission diagnostics; not network attempts.",
            get(value),
        );
    }
    o.family(
        "fetch_evicted_service_total",
        "counter",
        "Service reached before eviction; transient process observations.",
    );
    for (i, stage) in ["unaccepted", "lookup", "peers", "fetch"]
        .iter()
        .enumerate()
    {
        o.value(
            "fetch_evicted_service_total",
            &format!("stage=\"{stage}\""),
            get(&p.evicted_service[i]),
        );
    }
    render_admission(&mut o, p);
    render_stream_pool(&mut o, p);
    render_hint_first_pool(&mut o, p);
    // Attempts and successes per transport; the success family replaces
    // the pool's unlabelled count (see `write_prometheus` for how the two
    // can differ). The uTP socket's own counters join when `dht.utp`
    // shares the DHT's port with it (CR-4).
    fetch.write_prometheus(fetch.utp_stats().as_ref(), &mut o.0);
    o.one(
        "fetch_duplicates_total",
        "counter",
        "Keys already queued or just fetched.",
        get(&p.duplicates),
    );
    o.family(
        "fetch_failures_total",
        "counter",
        "Failed fetch attempts by kind.",
    );
    for (kind, label) in FAILURE_KINDS {
        o.value(
            "fetch_failures_total",
            &format!("kind=\"{label}\""),
            p.failure_count(kind),
        );
    }
    o.family(
        "fetch_lost_total",
        "counter",
        "Keys that left the pool without metadata, by reason.",
    );
    for (loss, label) in LOSSES {
        o.value(
            "fetch_lost_total",
            &format!("reason=\"{label}\""),
            p.lost_count(loss),
        );
    }

    let w = m.writer_stats();
    o.one(
        "writer_stored_total",
        "counter",
        "Torrents newly stored.",
        get(&w.stored),
    );
    o.one(
        "writer_existing_total",
        "counter",
        "Fetched torrents that were already stored.",
        get(&w.existing),
    );
    o.one(
        "writer_invalid_total",
        "counter",
        "Verified dictionaries that aren't usable metainfo.",
        get(&w.invalid),
    );
    o.one(
        "writer_blocked_total",
        "counter",
        "Torrents dropped by a content filter rule.",
        get(&w.blocked),
    );
    o.one(
        "writer_quarantined_total",
        "counter",
        "Torrents held in quarantine by a content filter rule.",
        get(&w.quarantined),
    );
    o.one(
        "writer_rediscovered_total",
        "counter",
        "Stored torrents seen again.",
        get(&w.rediscovered),
    );
    o.one(
        "writer_filter_false_positives_total",
        "counter",
        "Have-filter answers the store contradicted.",
        get(&w.false_positives),
    );
    o.one(
        "writer_transactions_total",
        "counter",
        "Store transactions committed.",
        get(&w.transactions),
    );
    o.one(
        "writer_errors_total",
        "counter",
        "Failed store writes.",
        get(&w.errors),
    );
    o.one(
        "writer_enriched_total",
        "counter",
        "Stored torrents enriched in the background (§6).",
        get(&w.enriched),
    );
    render_core_rejudge(&mut o, w);
    o.family(
        "unverified_evicted_total",
        "counter",
        "BitTorrent unverified items dropped, by reason: past a source's cap, past the \
         total cap, or aged out.",
    );
    for (label, n) in [
        ("cap_source", &w.unverified.evicted_cap_source),
        ("cap_total", &w.unverified.evicted_cap_total),
        ("aged", &w.unverified.evicted_aged),
    ] {
        o.value(
            "unverified_evicted_total",
            &format!("reason=\"{label}\""),
            get(n),
        );
    }
    o.one(
        "writer_last_commit_seconds",
        "gauge",
        "Unix time of the last commit.",
        get(&w.last_commit),
    );

    render_gate(&mut o, m.gate());

    let l = m.lease_stats();
    o.one(
        "leases_granted_total",
        "counter",
        "New keys leased to a worker (each counted as harvested once).",
        get(&l.granted),
    );
    o.one(
        "leases_held_total",
        "counter",
        "Claims for keys already leased; their source joined the lease.",
        get(&l.held),
    );
    o.one(
        "leases_stale_total",
        "counter",
        "Reports and results under a token that was no longer current.",
        get(&l.stale),
    );
    o.one(
        "leases_expired_total",
        "counter",
        "Leases taken back from silent workers.",
        get(&l.expired),
    );
    o.one(
        "leases_outstanding",
        "gauge",
        "Keys leased and in flight.",
        get(&l.outstanding),
    );

    // Remote workers' results (WK-9), all 0 on a single machine.
    let r = &m.remote().stats;
    o.family(
        "remote_records_total",
        "counter",
        "Records in remote workers' Results batches, by what became of them.",
    );
    for (label, c) in [
        ("committed", &r.committed),
        ("stale", &r.stale),
        ("late", &r.late),
        ("late_refused", &r.late_refused),
        ("purged", &r.purged),
        ("refused", &r.refused),
        ("clear", &r.clear),
        ("unopened", &r.unopened),
    ] {
        o.value(
            "remote_records_total",
            &format!("outcome=\"{label}\""),
            get(c),
        );
    }
    o.one(
        "remote_undecodable_total",
        "counter",
        "Results or Counters payloads that didn't decode (answered, then dropped).",
        get(&r.undecodable),
    );
    o.one(
        "remote_backpressure_total",
        "counter",
        "Results batches refused for now because the intake's queue was full.",
        get(&r.backpressure),
    );
    o.family(
        "remote_hints_total",
        "counter",
        "Peer hints relayed in memory, or dropped by the network policy.",
    );
    o.value("remote_hints_total", "outcome=\"relayed\"", get(&r.hints));
    o.value(
        "remote_hints_total",
        "outcome=\"dropped\"",
        get(&r.hints_dropped),
    );
    o.family(
        "remote_counters_total",
        "counter",
        "Counters from remote workers, accepted or refused.",
    );
    o.value(
        "remote_counters_total",
        "outcome=\"accepted\"",
        get(&r.counters),
    );
    o.value(
        "remote_counters_total",
        "outcome=\"refused\"",
        get(&r.counters_refused),
    );
    o.one(
        "remote_grants_held_back_total",
        "counter",
        "New leases not granted while the writer was behind (per key).",
        get(&r.held_back),
    );
    o.one(
        "remote_parked_total",
        "counter",
        "Waiting keys handed to the built-in worker while no cluster server ran.",
        get(&r.parked),
    );
    o.one(
        "remote_parked_refused_total",
        "counter",
        "Waiting keys the built-in worker refused (held or blocked); their leases ended.",
        get(&r.parked_refused),
    );

    let h = m.have();
    o.one(
        "have_entries",
        "gauge",
        "Hashes in the have-filter.",
        h.len(),
    );
    o.one(
        "have_capacity",
        "gauge",
        "Have-filter capacity before a rebuild.",
        h.capacity(),
    );
    o.one(
        "have_bytes",
        "gauge",
        "Have-filter memory.",
        h.memory_bytes(),
    );

    if let Some(d) = dht {
        render_routing(&mut o, d);
        o.one(
            "dht_outstanding",
            "gauge",
            "Queries awaiting a reply.",
            d.outstanding,
        );
        render_reply_ratio(&mut o, d);
        o.one(
            "dht_packets_in_total",
            "counter",
            "UDP packets received.",
            d.packets_in,
        );
        o.one(
            "dht_packets_out_total",
            "counter",
            "UDP packets sent.",
            d.packets_out,
        );
        o.one(
            "dht_malformed_total",
            "counter",
            "Undecodable packets received.",
            d.malformed_in,
        );
        o.one(
            "dht_utp_in_total",
            "counter",
            "Datagrams on the DHT's port handed to uTP (dht.utp).",
            d.utp_in,
        );
        o.one(
            "dht_denied_total",
            "counter",
            "Packets to or from addresses on a subscribed IP blocklist.",
            d.denied,
        );
        o.one(
            "dht_queries_in_total",
            "counter",
            "Queries received.",
            d.queries_in,
        );
        o.one(
            "dht_queries_out_total",
            "counter",
            "Queries sent.",
            d.queries_out,
        );
        o.one(
            "dht_responses_in_total",
            "counter",
            "Responses received.",
            d.responses_in,
        );
        o.one(
            "dht_timeouts_total",
            "counter",
            "Queries that timed out.",
            d.timeouts,
        );
        o.one(
            "dht_throttled_total",
            "counter",
            "Queries held back by the rate limit.",
            d.throttled,
        );
        o.one(
            "dht_peer_admitted_total",
            "counter",
            "Owned peer requests admitted.",
            d.peer_admitted,
        );
        o.one(
            "dht_peer_rejected_total",
            "counter",
            "Peer requests rejected without ownership.",
            d.peer_rejected,
        );
        o.family(
            "dht_peer_rejection_reasons_total",
            "counter",
            "Exclusive actor rejection reasons; caller closure precedes pause and capacity.",
        );
        for (reason, value) in [
            ("capacity", d.peer_rejected_capacity),
            ("paused", d.peer_rejected_paused),
            ("caller_closed", d.peer_rejected_caller_closed),
        ] {
            o.value(
                "dht_peer_rejection_reasons_total",
                &format!("reason=\"{reason}\""),
                value,
            );
        }
        render_capacity_sources(&mut o, d);
        render_capacity_asks(&mut o, d);
        for (name, value) in [
            ("dht_peer_ack_failed_total", d.peer_ack_failed),
            ("dht_peer_command_full_total", d.peer_command_full),
            ("dht_peer_command_closed_total", d.peer_command_closed),
        ] {
            o.one(
                name,
                "counter",
                "Pre-ownership delivery failure; not an accepted attempt.",
                value,
            );
        }
        render_permit_returns(&mut o, d);
        render_hints(&mut o, d);
        render_ledger(&mut o, d);
        render_stream_dht(&mut o, d);
        render_target_prefixes(&mut o, d);
        o.one(
            "dht_peer_cancelled_total",
            "counter",
            "Active peer requests cancelled by the caller.",
            d.peer_cancelled,
        );
        o.family(
            "dht_peer_queued_dropped_total",
            "counter",
            "Admitted peer requests dropped while queued, never started.",
        );
        for (i, why) in lodestar_dht::node::QueuedDrop::ALL.iter().enumerate() {
            o.value(
                "dht_peer_queued_dropped_total",
                &format!("reason=\"{}\"", why.as_str()),
                d.peer_queued_dropped[i],
            );
        }
        o.one(
            "dht_peer_active",
            "gauge",
            "Active logical peer requests across families.",
            d.peer_active,
        );
        o.one(
            "dht_peer_queued",
            "gauge",
            "Accepted peer requests awaiting dispatch.",
            d.peer_queued,
        );
        o.one(
            "dht_lookup_scheduled",
            "gauge",
            "Lookups scheduled for continuation.",
            d.lookup_scheduled,
        );
        o.one(
            "dht_lookup_deadlines_total",
            "counter",
            "Lookup legs terminated by deadline.",
            d.lookup_deadlines,
        );
        render_soft_timeout(&mut o, d);
        o.one(
            "dht_sample_frontier",
            "gauge",
            "Eligible sample frontier candidates.",
            d.sample_frontier,
        );
        o.one(
            "dht_sample_suppression_seconds",
            "gauge",
            "Seconds until sampling may start; at most 10 s after a start, 60 s in a crash loop.",
            d.sample_suppression_seconds,
        );
        render_restart(&mut o, d);
        o.one(
            "dht_sample_cooling",
            "gauge",
            "Sampler cooldown obligations; also the indexed expiry count.",
            d.sample_cooling,
        );
        render_sample_cooling(&mut o, d);
        o.one(
            "dht_sample_inflight",
            "gauge",
            "Reserved sample transactions.",
            d.sample_inflight,
        );
        o.one(
            "dht_sample_stale_total",
            "counter",
            "Stale sampler completions ignored.",
            d.sample_stale,
        );
        o.one(
            "dht_sample_deferred_total",
            "counter",
            "Sample work deferred by state capacity.",
            d.sample_deferred,
        );
        render_sampler_full(&mut o, d);
        render_sampler_streaks(&mut o, d);
        o.one(
            "dht_lookups_completed_total",
            "counter",
            "get_peers lookups finished.",
            d.lookups_completed,
        );
        o.one(
            "dht_scrapes_requested_total",
            "counter",
            "BEP 33 scrapes asked of the DHT node.",
            d.scrapes_requested,
        );
        o.one(
            "dht_scrapes_completed_total",
            "counter",
            "BEP 33 scrape lookups finished.",
            d.scrapes_completed,
        );
        o.one(
            "dht_scrapes_with_responders_total",
            "counter",
            "BEP 33 scrapes where at least one node sent filters.",
            d.scrapes_with_responders,
        );
        o.one(
            "dht_scrapes_dropped_total",
            "counter",
            "BEP 33 scrapes refused because the queue was full.",
            d.scrapes_dropped,
        );
        o.one(
            "dht_harvest_dropped_total",
            "counter",
            "Harvests dropped because the pipeline was full.",
            d.harvest_dropped,
        );
        o.family(
            "dht_harvested_total",
            "counter",
            "Info hashes harvested by strategy.",
        );
        o.value(
            "dht_harvested_total",
            "strategy=\"sample\"",
            d.harvested_sample,
        );
        o.value(
            "dht_harvested_total",
            "strategy=\"get_peers\"",
            d.harvested_get_peers,
        );
        o.value(
            "dht_harvested_total",
            "strategy=\"announce\"",
            d.harvested_announce,
        );
    }
    if let Some(n) = crate::notify_dispatch::published() {
        render_notify(&mut o, &n);
    }
    o.0
}

/// X-notify-dispatch: deliveries by channel and what was given up, from the
/// running dispatcher (`docs/metrics.md`, "Notification delivery").
/// Counts only: never a search, a name or an address.
fn render_notify(o: &mut Out, n: &crate::notify_dispatch::DispatchStats) {
    use crate::settings::notifications::Channel;
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let name = |c: Channel| match c {
        Channel::Ntfy => "ntfy",
        Channel::Discord => "discord",
        Channel::Email => "email",
        Channel::Webhook => "webhook",
    };
    for (family, help, counts) in [
        (
            "notify_delivered_total",
            "Notifications a channel accepted, by channel, after any retries.",
            &n.delivered,
        ),
        (
            "notify_failed_total",
            "Notifications a channel didn't accept after their retries, by channel.",
            &n.failed,
        ),
    ] {
        o.family(family, "counter", help);
        for (at, c) in crate::notify_dispatch::CHANNELS.into_iter().enumerate() {
            o.value(
                family,
                &format!("channel=\"{}\"", name(c)),
                get(&counts[at]),
            );
        }
    }
    o.one(
        "notify_retries_total",
        "counter",
        "Notification send attempts beyond each one's first, delivered or not.",
        get(&n.retries),
    );
    o.one(
        "notify_dropped_total",
        "counter",
        "Update events dropped because the notification inbox was full.",
        get(&n.dropped),
    );
    o.one(
        "notify_empty_total",
        "counter",
        "Notifications not sent: none of their results is shown any more, or their channel left the route.",
        get(&n.empty),
    );
    o.one(
        "notify_stale_total",
        "counter",
        "Notifications given up: sent once more already, left pending too long, or unreadable 3 times.",
        get(&n.stale),
    );
    o.one(
        "notify_unset_total",
        "counter",
        "Notifications given up because their channel was no longer set up.",
        get(&n.unset),
    );
}

/// X-vpn-bind: the crawl's interface, only with one set. Whether it's up
/// and how often it went down; never its name or addresses.
fn render_vpn(o: &mut Out, guard: Option<&lodestar_network_policy::iface::Guard>) {
    let Some(guard) = guard else { return };
    o.one(
        "crawl_interface_up",
        "gauge",
        "Whether the network interface the crawl is limited to is usable (0: VPN down).",
        u8::from(guard.state().is_up()),
    );
    o.one(
        "crawl_interface_trips_total",
        "counter",
        "Times the crawl's network interface went from usable to down.",
        guard.trips(),
    );
}

/// The core re-judge's stalled ranges (X-rejudge-stall), as the writer
/// last set them.
fn render_core_rejudge(o: &mut Out, w: &lodestar_pipeline::WriterStats) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    o.one(
        "core_rejudge_stalled_ranges",
        "gauge",
        "Ranges of stored torrents the core re-judge skipped because most wouldn't read, still to judge again.",
        get(&w.core_stalled_ranges),
    );
    o.one(
        "core_rejudge_stalled_rows",
        "gauge",
        "Stored torrents in the core re-judge's skipped ranges.",
        get(&w.core_stalled_rows),
    );
}

/// The verify feeder's families (X-import-verify-refetch, docs/metrics.md
/// "Verify feeder"): all zero while it doesn't run.
fn verify_feed(o: &mut Out, m: &Monitor) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let v = m.verify_stats();
    o.family(
        "verify_feed_queued_total",
        "counter",
        "Imports queued for their verified info dict, by how they were found.",
    );
    for (via, n) in [
        ("opened", &v.queued_opened),
        ("sighting", &v.queued_sighting),
        ("sweep", &v.queued_sweep),
    ] {
        o.value(
            "verify_feed_queued_total",
            &format!("via=\"{via}\""),
            get(n),
        );
    }
    o.one(
        "verify_feed_upgraded_total",
        "counter",
        "Queued imports a verified info dict upgraded.",
        get(&v.upgraded),
    );
    o.family(
        "verify_feed_lost_total",
        "counter",
        "Imports the feeder didn't verify, by reason.",
    );
    for (reason, n) in [
        ("no_metadata", &v.lost_no_metadata),
        ("queue_full", &v.lost_queue_full),
    ] {
        o.value(
            "verify_feed_lost_total",
            &format!("reason=\"{reason}\""),
            get(n),
        );
    }
    o.one(
        "verify_feed_in_flight",
        "gauge",
        "Imports queued and not yet fetched or lost.",
        get(&v.in_flight),
    );
    o.one(
        "verify_feed_cursor",
        "gauge",
        "The last torrent id the walk has read this pass.",
        get(&v.cursor),
    );
    o.one(
        "verify_feed_max_id",
        "gauge",
        "The highest torrent id when the walk last read.",
        get(&v.max_id),
    );
}

/// Each running plugin's egress and kill switch (SRC-5, `docs/metrics.md`
/// "Source egress and kill switch"). A plugin that isn't running, or has
/// no egress, has no series.
fn render_egress(o: &mut Out, sources: &[lodestar_pipeline::SourceStatus]) {
    use lodestar_sources::{RouteKind, RouteState};
    let live: Vec<_> = sources
        .iter()
        .filter_map(|s| Some((s.plugin, &s.egress.as_ref()?.status)))
        .collect();
    o.family(
        "source_egress_up",
        "gauge",
        "1 when the plugin's route is up (or direct), 0 when its kill switch is down or the \
         route hasn't been checked yet.",
    );
    for (plugin, st) in &live {
        let route = match st.route {
            RouteKind::Direct => "direct",
            RouteKind::BindAddress => "bind_address",
            RouteKind::Interface => "interface",
            RouteKind::Socks5 => "socks5",
        };
        o.value(
            "source_egress_up",
            &format!("plugin=\"{plugin}\",route=\"{route}\""),
            u8::from(st.route == RouteKind::Direct || st.state == RouteState::Up),
        );
    }
    o.family(
        "source_egress_requests_total",
        "counter",
        "The plugin's HTTP requests by outcome.",
    );
    for (plugin, st) in &live {
        let c = st.counters;
        for (outcome, n) in [
            ("answered", c.answered),
            ("kill_switch_refused", c.kill_switch_refusals),
            ("kill_switch_aborted", c.kill_switch_aborts),
            ("policy_refused", c.policy_refusals),
            ("transport_failed", c.transport_failures),
        ] {
            o.value(
                "source_egress_requests_total",
                &format!("plugin=\"{plugin}\",outcome=\"{outcome}\""),
                n,
            );
        }
    }
    o.family(
        "source_egress_trips_total",
        "counter",
        "Times the plugin's route went from up or unchecked to down.",
    );
    for (plugin, st) in &live {
        o.value(
            "source_egress_trips_total",
            &format!("plugin=\"{plugin}\""),
            st.counters.trips,
        );
    }
}

/// The crawler gate (owner-decisions §2.25): new verified records and the
/// same records searchable, by origin; every excluded outcome by reason;
/// and the time from first sighting to searchable.
fn render_gate(o: &mut Out, g: &GateStats) {
    o.family(
        "metadata_new_verified_total",
        "counter",
        "Unique new infohashes fetched and verified in this run and committed as stored.",
    );
    for (origin, label) in ORIGINS {
        o.value(
            "metadata_new_verified_total",
            &format!("origin=\"{label}\""),
            g.new_verified(origin),
        );
    }
    o.family(
        "searchable_new_total",
        "counter",
        "Of those, records the search index has committed.",
    );
    for (origin, label) in ORIGINS {
        o.value(
            "searchable_new_total",
            &format!("origin=\"{label}\""),
            g.searchable_new(origin),
        );
    }
    o.family(
        "metadata_excluded_total",
        "counter",
        "Outcomes that don't count towards the gate, by reason.",
    );
    for (reason, label) in EXCLUDED {
        o.value(
            "metadata_excluded_total",
            &format!("reason=\"{label}\""),
            g.excluded(reason),
        );
    }
    // The backlog's share is read first, with Acquire: the gate adds every
    // sample to the total before the backlog's, with Release, so read in
    // this order a scrape never shows more in the backlog than in the total.
    let backlog_counts = g.backlog_latency.cumulative_acquire();
    let backlog_sum = g.backlog_latency.sum_acquire();
    let backlog_dropped = g.backlog_dropped.load(Ordering::Acquire);
    let name = "discovery_to_searchable_seconds";
    o.family(
        name,
        "histogram",
        "Seconds from a new record's first sighting in this run to searchable.",
    );
    let counts = g.latency.cumulative();
    for (le, n) in LATENCY_BUCKETS.iter().zip(counts) {
        o.value(&format!("{name}_bucket"), &format!("le=\"{le}\""), n);
    }
    o.value(
        &format!("{name}_bucket"),
        "le=\"+Inf\"",
        counts[LATENCY_BUCKETS.len()],
    );
    o.value(&format!("{name}_sum"), "", g.latency.sum());
    // The `+Inf` bucket, so the two always agree within a scrape.
    o.value(&format!("{name}_count"), "", counts[LATENCY_BUCKETS.len()]);
    o.one(
        "discovery_to_searchable_dropped_total",
        "counter",
        "Latency measurements dropped because their bounded queue was full.",
        g.dropped.load(Ordering::Relaxed),
    );
    // X-latency-searchable: the samples that met the admission backlog
    // regime; the clear regime, those that never did, is the total less
    // these.
    let name = "discovery_to_searchable_backlog_seconds";
    o.family(
        name,
        "histogram",
        "Of discovery_to_searchable_seconds, the records that met an admission backlog.",
    );
    let counts = backlog_counts;
    for (le, n) in LATENCY_BUCKETS.iter().zip(counts) {
        o.value(&format!("{name}_bucket"), &format!("le=\"{le}\""), n);
    }
    o.value(
        &format!("{name}_bucket"),
        "le=\"+Inf\"",
        counts[LATENCY_BUCKETS.len()],
    );
    o.value(&format!("{name}_sum"), "", backlog_sum);
    o.value(&format!("{name}_count"), "", counts[LATENCY_BUCKETS.len()]);
    o.one(
        "discovery_to_searchable_backlog_dropped_total",
        "counter",
        "Of the dropped measurements, those that had met an admission backlog.",
        backlog_dropped,
    );
}

/// The search index's counters (§8). `mmap` is
/// [`lodestar_search::SearchIndex::mmap_cache_entries`] (torrent index,
/// file index); `None` (a RAM index) leaves its gauge out. `segments` is
/// [`lodestar_search::SearchIndex::segment_counts`], in the same order.
pub fn render_search(
    out: &mut String,
    docs: u64,
    stats: &lodestar_search::IndexStats,
    mmap: Option<[u64; 2]>,
    segments: [u64; 2],
) {
    let mut o = Out(std::mem::take(out));
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    o.one(
        "search_docs",
        "gauge",
        "Torrents in the search index.",
        docs,
    );
    o.one(
        "search_watermark",
        "gauge",
        "Highest torrent id searchable.",
        stats.watermark.load(Ordering::Relaxed),
    );
    o.one(
        "search_indexed_total",
        "counter",
        "Torrents indexed or re-indexed since start, counted at commit.",
        get(&stats.indexed),
    );
    o.one(
        "search_commits_total",
        "counter",
        "Index commits.",
        get(&stats.commits),
    );
    o.one(
        "search_errors_total",
        "counter",
        "Indexer errors (store reads and commits); each is retried.",
        get(&stats.errors),
    );
    o.one(
        "search_last_commit_seconds",
        "gauge",
        "Unix time of the last index commit.",
        get(&stats.last_commit),
    );
    // X-index-watermark-guard: the reindex log and what holds its floor.
    let log = *stats.reindex_log.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(log) = log {
        let seq = |v: i64| v.max(0) as u64;
        o.one(
            "reindex_log_head",
            "gauge",
            "Newest reindex log entry issued.",
            seq(log.head),
        );
        o.one(
            "reindex_log_entries",
            "gauge",
            "Reindex log entries not yet pruned.",
            seq(log.head - log.pruned_through),
        );
        if log.head > log.pruned_through {
            o.one(
                "reindex_log_oldest",
                "gauge",
                "Oldest reindex log entry left.",
                seq(log.pruned_through + 1),
            );
        }
        if let Some(floor) = log.floor {
            o.one(
                "reindex_log_floor",
                "gauge",
                "Highest reindex log seq the prune may take.",
                seq(floor),
            );
        }
        let pins = [
            ("live", log.live),
            ("rebuild", log.rebuild),
            ("percolator", log.percolator),
            ("aside", log.aside),
        ];
        if pins.iter().any(|(_, v)| v.is_some()) {
            let name = "reindex_log_pin";
            o.family(
                name,
                "gauge",
                "The reindex log seq each holder keeps the prune's floor at or below.",
            );
            for (by, v) in pins {
                if let Some(v) = v {
                    o.value(name, &format!("by=\"{by}\""), seq(v));
                }
            }
        }
    }
    if let Some([main, files]) = mmap {
        let name = "search_mmap_cache_entries";
        o.family(
            name,
            "gauge",
            "Live mappings each index's mmap cache kept at its latest prune (after each commit).",
        );
        o.value(name, "index=\"main\"", main);
        o.value(name, "index=\"files\"", files);
    }
    let name = "search_segments";
    o.family(
        name,
        "gauge",
        "Live segments in each index's current searcher.",
    );
    o.value(name, "index=\"main\"", segments[0]);
    o.value(name, "index=\"files\"", segments[1]);
    *out = o.0;
}

/// Scrape outcome labels, by [`lodestar_pipeline::health::Outcome`] code.
pub const SCRAPE_OUTCOMES: [&str; 6] = ["ok", "timeout", "banned", "error", "skipped", "late"];

pub fn health_name(h: Health) -> &'static str {
    match h {
        Health::Ok => "ok",
        Health::Backoff => "backoff",
        Health::Down => "down",
        Health::Banned => "banned",
    }
}

/// The scrape scheduler's counters and the hot columns (§15, §7).
/// Trackers are labelled by id: an HTTP tracker URL can carry a passkey,
/// and `/metrics` is open.
pub fn render_scrape(out: &mut String, health: &HealthHandle, swarm_updates: u64) {
    let mut o = Out(std::mem::take(out));
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let st = health.stats();
    o.one(
        "scrape_rounds_total",
        "counter",
        "Scrape rounds started.",
        get(&st.rounds),
    );
    o.family(
        "scrape_torrents_total",
        "counter",
        "Torrents scraped, by what the round found.",
    );
    for (label, v) in [
        ("alive", &st.alive),
        ("dead", &st.dead),
        ("unreached", &st.unreached),
    ] {
        o.value(
            "scrape_torrents_total",
            &format!("result=\"{label}\""),
            get(v),
        );
    }
    o.one(
        "scrape_suspect_total",
        "counter",
        "Scrapes the swarm-consistency check flagged as fake seeding.",
        get(&st.suspect),
    );
    o.one(
        "scrape_private_skipped_total",
        "counter",
        "Private torrents taken from a lane and never scraped.",
        get(&st.private_skipped),
    );
    o.one(
        "scrape_fresh_skipped_total",
        "counter",
        "Torrents dropped from a lane as already fresh: hints for recent scrapes, and new or due torrents scraped since they were queued.",
        get(&st.fresh_skipped),
    );
    o.one(
        "scrape_dht_busy_total",
        "counter",
        "DHT scrapes not asked because the node was busy with others.",
        get(&st.dht_busy),
    );
    o.one(
        "scrape_hints_dropped_total",
        "counter",
        "Interest and rediscovery hints dropped because a lane was full.",
        get(&st.hints_dropped),
    );
    o.one(
        "scrape_dht_requested_total",
        "counter",
        "DHT (BEP 33) scrapes the scheduler asked for.",
        get(&st.dht_requested),
    );
    o.one(
        "scrape_dht_estimates_total",
        "counter",
        "DHT scrapes that returned an estimate.",
        get(&st.dht_estimates),
    );
    o.one(
        "scrape_stored_total",
        "counter",
        "Scrape results committed to the store.",
        swarm_updates,
    );
    let trackers = health.trackers();
    o.family(
        "tracker_rounds_total",
        "counter",
        "Scrape rounds per tracker, by outcome.",
    );
    for t in &trackers {
        for (code, label) in SCRAPE_OUTCOMES.iter().enumerate() {
            o.value(
                "tracker_rounds_total",
                &format!("tracker=\"{}\",outcome=\"{label}\"", t.id),
                t.rounds[code],
            );
        }
    }
    o.family(
        "tracker_health",
        "gauge",
        "Tracker health: 0 ok, 1 backoff, 2 down, 3 banned.",
    );
    for t in &trackers {
        o.value(
            "tracker_health",
            &format!("tracker=\"{}\"", t.id),
            t.health as u8,
        );
    }
    *out = o.0;
}

/// The hot columns' size: they're always held (last seen, search), with
/// scraping on or off.
pub fn render_hot(out: &mut String, hot: &HotColumns) {
    let mut o = Out(std::mem::take(out));
    o.one(
        "hot_columns_ids",
        "gauge",
        "One past the highest torrent id in the hot columns.",
        hot.len(),
    );
    o.one(
        "hot_columns_bytes",
        "gauge",
        "Memory held by the hot columns.",
        hot.memory_bytes(),
    );
    *out = o.0;
}

/// Coordinated admission (CR-ADM): all zero with the switch off.
fn render_admission(o: &mut Out, p: &lodestar_sources::PoolStats) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let labelled =
        |o: &mut Out, name: &str, help: &str, rows: &[(&str, &std::sync::atomic::AtomicU64)]| {
            o.family(name, "counter", help);
            for (labels, value) in rows {
                o.value(name, labels, get(value));
            }
        };
    let kinds = ["arrival", "retry", "requeue"];
    labelled(
        o,
        "fetch_admission_waits_total",
        "Keys due a lookup that queued for a permit.",
        &[
            ("kind=\"arrival\"", &p.admission_waits[0]),
            ("kind=\"retry\"", &p.admission_waits[1]),
            ("kind=\"requeue\"", &p.admission_waits[2]),
        ],
    );
    labelled(
        o,
        "fetch_admission_wait_cancelled_total",
        "Waiters that left without a request; no network attempt.",
        &[
            ("reason=\"evicted\"", &p.admission_wait_cancelled[0]),
            ("reason=\"peers\"", &p.admission_wait_cancelled[1]),
        ],
    );
    o.one(
        "fetch_admission_wakeups_total",
        "counter",
        "Times a returned permit woke the pool.",
        get(&p.admission_wakeups),
    );
    o.family(
        "fetch_admission_grants_total",
        "counter",
        "Requests granted finder permits.",
    );
    for (k, kind) in kinds.iter().enumerate() {
        for (c, class) in ["interactive", "background", "hinted"].iter().enumerate() {
            o.value(
                "fetch_admission_grants_total",
                &format!("kind=\"{kind}\",class=\"{class}\""),
                get(&p.admission_grants[k][c]),
            );
        }
    }
    labelled(
        o,
        "fetch_admission_refusals_total",
        "Permitted requests not accepted; no attempt or back-off used.",
        &[
            ("reason=\"refused\"", &p.admission_refusals[0]),
            ("reason=\"unacknowledged\"", &p.admission_refusals[1]),
        ],
    );
    o.one(
        "fetch_admission_holds_total",
        "counter",
        "One-second finder holds after a refusal.",
        get(&p.admission_holds),
    );
    labelled(
        o,
        "fetch_admission_permit_returns_total",
        "Permits returned in the pool.",
        &[
            ("boundary=\"finder_full\"", &p.admission_permit_returns[0]),
            ("boundary=\"finder_closed\"", &p.admission_permit_returns[1]),
            ("boundary=\"unused\"", &p.admission_permit_returns[2]),
        ],
    );
    o.one(
        "fetch_admission_waiters",
        "gauge",
        "Keys waiting for a lookup.",
        get(&p.admission_waiters),
    );
    o.one(
        "fetch_admission_permits_in_use",
        "gauge",
        "Finder permits held by requests.",
        get(&p.admission_permits_in_use),
    );
    o.one(
        "fetch_admission_oldest_wait_seconds",
        "gauge",
        "Seconds the longest-waiting head of an admission queue has waited.",
        get(&p.admission_oldest_wait_secs),
    );
    o.one(
        "fetch_admission_backlog",
        "gauge",
        "1 while the admission backlog regime holds, else 0.",
        get(&p.admission_backlog),
    );
    o.one(
        "fetch_admission_backlog_entered_total",
        "counter",
        "Times the admission backlog regime began.",
        get(&p.admission_backlog_entered),
    );
    o.one(
        "fetch_admission_backlog_seconds_total",
        "counter",
        "Seconds spent in the admission backlog regime.",
        get(&p.admission_backlog_secs),
    );
}

/// CR-HINT-FIRST's pool families (docs/metrics.md); all zero with
/// `dht.hint_first` off.
fn render_hint_first_pool(o: &mut Out, p: &lodestar_sources::PoolStats) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    o.one(
        "fetch_hint_keys_total",
        "counter",
        "New keys taken with a trusted responder hint, for the T1 tier.",
        get(&p.hint_keys),
    );
    o.one(
        "fetch_hint_ignored_total",
        "counter",
        "Hint marks ignored: an untrusted source, the switch off, or a private or interactive key.",
        get(&p.hint_ignored),
    );
    o.one(
        "fetch_hint_t1_waits_total",
        "counter",
        "Hinted keys that waited for a lookup in the T1 tier.",
        get(&p.hint_t1_waits),
    );
    o.family(
        "fetch_hint_t1_left_total",
        "counter",
        "Hinted keys that left T1 for their ordinary queue.",
    );
    for (i, why) in ["full", "aged"].iter().enumerate() {
        o.value(
            "fetch_hint_t1_left_total",
            &format!("reason=\"{why}\""),
            get(&p.hint_t1_left[i]),
        );
    }
    o.one(
        "fetch_hint_lookups_total",
        "counter",
        "Hinted keys' first lookups sent, from T1 or at once.",
        get(&p.hint_lookups),
    );
    o.one(
        "fetch_hint_t1_waiting",
        "gauge",
        "T1 queue entries, live or stale.",
        get(&p.hint_t1_waiting),
    );
}

/// CR-1a-S's streaming families on the pool's side (docs/metrics.md).
fn render_stream_pool(o: &mut Out, p: &lodestar_sources::PoolStats) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    o.one(
        "fetch_stream_batches_total",
        "counter",
        "Peer batches read from streaming lookups.",
        get(&p.stream_batches),
    );
    o.one(
        "fetch_stream_peers_capped_total",
        "counter",
        "Streamed peers turned away because the key already held its peer cap.",
        get(&p.stream_peers_capped),
    );
    o.family(
        "fetch_stream_terminals_total",
        "counter",
        "Streaming lookup ends the pool saw, by kind.",
    );
    for (i, t) in lodestar_sources::Terminal::ALL.iter().enumerate() {
        o.value(
            "fetch_stream_terminals_total",
            &format!("kind=\"{}\"", t.label()),
            get(&p.stream_terminals[i]),
        );
    }
    o.one(
        "fetch_stream_first_fetch_seconds_total",
        "counter",
        "Time from a key's first streamed batch to its first fetch start.",
        format_args!("{:.3}", get(&p.stream_first_fetch_millis) as f64 / 1000.0),
    );
    o.one(
        "fetch_stream_first_fetches_total",
        "counter",
        "Keys whose first fetch followed a streamed batch.",
        get(&p.stream_first_fetches),
    );
}

/// X-capacity-rejection-source: the actor's capacity refusals by the
/// caller's request (docs/metrics.md). A fixed set from the code; the
/// values sum to `dht_peer_rejection_reasons_total{reason="capacity"}`.
fn render_capacity_sources(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::CapacitySource;
    o.family(
        "dht_peer_capacity_rejections_total",
        "counter",
        "Capacity rejections by the caller's request: final or stream, with or without an admission permit.",
    );
    for source in CapacitySource::ALL {
        o.value(
            "dht_peer_capacity_rejections_total",
            &format!("source=\"{}\"", source.as_str()),
            d.peer_capacity_rejections[source as usize],
        );
    }
}

/// X-capacity-source-by-pool-reason: the actor's capacity refusals by why
/// the caller asked (docs/metrics.md): the fetch pool's own wait kind and
/// queue class, or `other`. A fixed set from the code; the values sum to
/// `dht_peer_rejection_reasons_total{reason="capacity"}`.
fn render_capacity_asks(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::Ask;
    o.family(
        "dht_peer_capacity_rejections_by_ask_total",
        "counter",
        "Capacity rejections by why the caller asked: the fetch pool's wait kind and queue class, or other.",
    );
    for ask in Ask::ALL {
        let (kind, class) = ask.labels();
        o.value(
            "dht_peer_capacity_rejections_by_ask_total",
            &format!("kind=\"{kind}\",class=\"{class}\""),
            d.peer_capacity_rejections_by_ask[ask.index()],
        );
    }
}

/// The routing tables' size, and how much of it is good: a node that
/// stops answering keeps its slot, so only the second shows a network
/// that has gone (X-routing-table-metric).
fn render_routing(o: &mut Out, d: &StatsSnapshot) {
    o.one(
        "dht_routing_nodes",
        "gauge",
        "Nodes in the routing tables.",
        d.routing_nodes,
    );
    o.one(
        "dht_routing_good_nodes",
        "gauge",
        "Routing-table nodes good: answered us within 15 minutes.",
        d.routing_good_nodes,
    );
}

/// `dht_reply_ratio`, left out until a query has resolved: unknown, not 0.
fn render_reply_ratio(o: &mut Out, d: &StatsSnapshot) {
    if let Some(ratio) = d.reply_ratio() {
        o.one(
            "dht_reply_ratio",
            "gauge",
            "Share of resolved queries answered: queries answered over those plus timeouts (collapses under NAT saturation).",
            ratio,
        );
    }
}

/// CR-1a-S's streaming families on the DHT's side (docs/metrics.md).
fn render_stream_dht(o: &mut Out, d: &StatsSnapshot) {
    o.one(
        "dht_peer_stream_batches_total",
        "counter",
        "Peer batches sent to streaming lookups.",
        d.peer_stream_batches,
    );
    o.one(
        "dht_peer_stream_backpressure_total",
        "counter",
        "Streamed peers dropped because the caller's batches were full.",
        d.peer_stream_backpressure,
    );
    o.one(
        "dht_peer_stream_seen_full_total",
        "counter",
        "Peers ignored once a streaming lookup had seen 32.",
        d.peer_stream_seen_full,
    );
    o.family(
        "dht_peer_stream_terminals_total",
        "counter",
        "Streaming lookup ends, by kind.",
    );
    for (i, end) in lodestar_dht::node::LookupEnd::ALL.iter().enumerate() {
        o.value(
            "dht_peer_stream_terminals_total",
            &format!("kind=\"{}\"", end.label()),
            d.peer_stream_terminals[i],
        );
    }
    o.one(
        "dht_peer_stream_first_batch_seconds_total",
        "counter",
        "Time from a streaming request's start to its first batch.",
        format_args!("{:.3}", d.peer_stream_first_batch_millis as f64 / 1000.0),
    );
    o.one(
        "dht_peer_stream_first_batches_total",
        "counter",
        "Streaming requests that sent a batch.",
        d.peer_stream_first_batches,
    );
}

/// Admission permits the DHT actor returned, by boundary (CR-ADM).
fn render_permit_returns(o: &mut Out, d: &StatsSnapshot) {
    o.family(
        "dht_peer_permit_returns_total",
        "counter",
        "Admission permits returned in the DHT actor, by boundary.",
    );
    for (i, why) in lodestar_dht::node::PermitReturn::ALL.iter().enumerate() {
        o.value(
            "dht_peer_permit_returns_total",
            &format!("boundary=\"{}\"", why.as_str()),
            d.peer_permit_returns[i],
        );
    }
}

/// CR-SOFT-TIMEOUT's two counters (docs/metrics.md, "Soft timeout"): 0
/// with `dht.soft_timeout` off.
fn render_soft_timeout(o: &mut Out, d: &StatsSnapshot) {
    o.one(
        "dht_soft_timeouts_total",
        "counter",
        "Lookup queries that stopped holding their leg after the soft timeout.",
        d.soft_timeouts,
    );
    o.one(
        "dht_soft_timeout_late_replies_total",
        "counter",
        "Soft-timed-out lookup queries answered before the query timeout.",
        d.soft_timeout_late,
    );
}

/// CR-LEDGER's lookup ledger (docs/metrics.md, "Lookup ledger").
fn render_ledger(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::{HintOutcome, LedgerEnd, QueryPurpose};
    let l = &d.ledger;
    let secs = |ms: u64| format!("{:.3}", ms as f64 / 1000.0);
    o.family(
        "dht_lookup_ended_total",
        "counter",
        "Peer requests ended, by why they ended.",
    );
    for (i, why) in LedgerEnd::ALL.iter().enumerate() {
        o.value(
            "dht_lookup_ended_total",
            &format!("reason=\"{}\"", why.as_str()),
            l.ended[i],
        );
    }
    o.family(
        "dht_lookup_residence_seconds_total",
        "counter",
        "Slot residence of ended peer requests, start to end, by why they ended.",
    );
    for (i, why) in LedgerEnd::ALL.iter().enumerate() {
        o.value(
            "dht_lookup_residence_seconds_total",
            &format!("reason=\"{}\"", why.as_str()),
            secs(l.residence_millis[i]),
        );
    }
    o.family(
        "dht_queries_sent_total",
        "counter",
        "DHT queries sent, by purpose; they sum to dht_queries_out_total.",
    );
    for (i, purpose) in QueryPurpose::ALL.iter().enumerate() {
        o.value(
            "dht_queries_sent_total",
            &format!("purpose=\"{}\"", purpose.as_str()),
            l.queries[i],
        );
    }
    let name = "dht_lookup_first_values_seconds";
    o.family(
        name,
        "histogram",
        "Ended peer requests that got values: seconds from start to the first.",
    );
    let h = &l.first_values;
    for (le, n) in lodestar_dht::node::FIRST_VALUES_MS.iter().zip(h.cumulative) {
        let le = *le as f64 / 1000.0;
        o.value(&format!("{name}_bucket"), &format!("le=\"{le}\""), n);
    }
    o.value(&format!("{name}_bucket"), "le=\"+Inf\"", h.count);
    o.value(&format!("{name}_sum"), "", secs(h.sum));
    o.value(&format!("{name}_count"), "", h.count);
    o.one(
        "dht_lookup_without_values_total",
        "counter",
        "Ended peer requests that never got values.",
        l.without_values,
    );
    let name = "dht_lookup_values";
    o.family(
        name,
        "histogram",
        "Distinct peer values each ended peer request found (at most 64).",
    );
    let h = &l.values;
    for (le, n) in lodestar_dht::node::VALUES_BUCKETS.iter().zip(h.cumulative) {
        o.value(&format!("{name}_bucket"), &format!("le=\"{le}\""), n);
    }
    o.value(&format!("{name}_bucket"), "le=\"+Inf\"", h.count);
    o.value(&format!("{name}_sum"), "", h.sum);
    o.value(&format!("{name}_count"), "", h.count);
    o.family(
        "dht_hint_outcomes_total",
        "counter",
        "Responder hints, by outcome.",
    );
    for (i, outcome) in HintOutcome::ALL.iter().enumerate() {
        o.value(
            "dht_hint_outcomes_total",
            &format!("outcome=\"{}\"", outcome.as_str()),
            l.hint_outcomes[i],
        );
    }
    o.one(
        "dht_lookup_slots_occupied",
        "gauge",
        "Occupied lookup slots: running peer requests, never queued ones, as of the last tick.",
        l.slots_occupied,
    );
    o.one(
        "dht_lookup_queued",
        "gauge",
        "Admitted peer requests waiting in the queue to start, as of the last tick.",
        l.queued,
    );
    o.one(
        "dht_lookup_slots_capacity",
        "gauge",
        "Peer request slots.",
        l.slots_capacity,
    );
}

/// CR-1a-H's responder-hint families (docs/metrics.md).
fn render_hints(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::{HintFallback, HintFirstSkip, HintReject};
    o.one(
        "dht_peer_lookup_seconds_total",
        "counter",
        "Run time of completed peer requests, admission to answer.",
        format_args!("{:.3}", d.peer_lookup_millis as f64 / 1000.0),
    );
    o.one(
        "dht_peer_lookups_answered_total",
        "counter",
        "Peer requests answered to a waiting caller.",
        d.peer_lookups_answered,
    );
    o.one(
        "dht_hints_captured_total",
        "counter",
        "Sample responders kept as hints for a new hash.",
        d.hints_captured,
    );
    o.family(
        "dht_hint_capture_rejected_total",
        "counter",
        "Sample responders not kept as hints, by reason.",
    );
    for (i, why) in HintReject::ALL.iter().enumerate() {
        o.value(
            "dht_hint_capture_rejected_total",
            &format!("reason=\"{}\"", why.as_str()),
            d.hint_capture_rejected[i],
        );
    }
    o.one(
        "dht_hints_expired_total",
        "counter",
        "Hints that expired before any lookup asked for them.",
        d.hints_expired,
    );
    o.one(
        "dht_hint_queries_total",
        "counter",
        "Direct get_peers sent to a hinted responder.",
        d.hint_queries,
    );
    o.family(
        "dht_hint_fallbacks_total",
        "counter",
        "Hints not used, the leg going straight to ordinary routing, by reason.",
    );
    for (i, why) in HintFallback::ALL.iter().enumerate() {
        o.value(
            "dht_hint_fallbacks_total",
            &format!("reason=\"{}\"", why.as_str()),
            d.hint_fallbacks[i],
        );
    }
    o.one(
        "dht_hint_useful_total",
        "counter",
        "Hinted get_peers replies that carried peers.",
        d.hint_useful,
    );
    o.one(
        "dht_hint_guard_skips_total",
        "counter",
        "Ordinary lookup queries skipped by a retained hint restriction.",
        d.hint_guard_skips,
    );
    o.one(
        "dht_hint_first_marked_total",
        "counter",
        "Sample hashes marked for the fetch pool's T1 tier (CR-HINT-FIRST).",
        d.hint_first_marked,
    );
    o.family(
        "dht_hint_first_skipped_total",
        "counter",
        "Replies' first new hashes not marked for T1, by reason.",
    );
    for (i, why) in HintFirstSkip::ALL.iter().enumerate() {
        o.value(
            "dht_hint_first_skipped_total",
            &format!("reason=\"{}\"", why.as_str()),
            d.hint_first_skipped[i],
        );
    }
    o.one(
        "dht_hints_held",
        "gauge",
        "Hashes holding responder hints.",
        d.hints_held,
    );
    o.one(
        "dht_hint_guard_entries",
        "gauge",
        "IPs the hint guard restricts.",
        d.hint_guard_entries,
    );
}

/// X-sample-cooling-metric: the sampler's cooldowns by why they began, and
/// its failed samples (docs/metrics.md). The reasons are a fixed set from
/// the code; they sum to `dht_sample_cooling`.
fn render_sample_cooling(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::CoolingReason;
    let name = "dht_sample_cooling_reason";
    o.family(
        name,
        "gauge",
        "Sampler cooldowns by why they began; they sum to dht_sample_cooling as of each maintenance tick.",
    );
    for (i, reason) in CoolingReason::ALL.iter().enumerate() {
        o.value(
            name,
            &format!("reason=\"{}\"", reason.as_str()),
            d.sample_cooling_reason[i],
        );
    }
    o.one(
        "dht_sample_failures_total",
        "counter",
        "BEP 51 samples that failed: timeouts and error replies (204 included).",
        d.sample_failures,
    );
}

/// CR-1b's target-prefix families (docs/metrics.md).
fn render_target_prefixes(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::TargetKind;
    for (name, help, values) in [
        (
            "dht_target_novel_nodes_total",
            "Reply contacts new to the sampler's frontier, by the random target that brought them.",
            &d.target_novel_nodes,
        ),
        (
            "dht_target_prefix_queries_total",
            "Queries sent with a prefix-cursor target (dht.target_prefixes), by kind.",
            &d.target_prefix_queries,
        ),
    ] {
        o.family(name, "counter", help);
        for (i, kind) in TargetKind::ALL.iter().enumerate() {
            o.value(name, &format!("kind=\"{}\"", kind.as_str()), values[i]);
        }
    }
    o.one(
        "dht_target_prefix_cycles_total",
        "counter",
        "Full passes of a prefix cursor over the 256 eight-bit prefixes.",
        d.target_prefix_cycles,
    );
    // Exported with CR-1b so sample hashes can be read per call.
    o.one(
        "dht_sample_sent_total",
        "counter",
        "BEP 51 sample_infohashes queries sent.",
        d.samples_sent,
    );
}

/// X-sampler-cooldown-split's sampler-full time and filter occupancy
/// (docs/metrics.md),
/// exported with the switch on or off so both arms of an A/B have it.
fn render_sampler_full(o: &mut Out, d: &StatsSnapshot) {
    o.one(
        "dht_sample_full_seconds_total",
        "counter",
        "Seconds the BEP 51 sampler could not admit a node while sampling was allowed.",
        d.sample_full_seconds,
    );
    o.one(
        "dht_sample_spill_slots",
        "gauge",
        "Spill filter slots in use (dht.sampler_cooldown_split), of 8388608.",
        d.sample_spill_slots,
    );
}

/// X-sampler-streak-metrics: the sampler's records, the streaks among them
/// whose short cooldown ended, and its streak events (docs/metrics.md).
/// The events are a fixed set from the code; `started` is the rest's sum
/// plus the streaks still held.
fn render_sampler_streaks(o: &mut Out, d: &StatsSnapshot) {
    use lodestar_dht::node::StreakEvent;
    o.one(
        "dht_sample_known",
        "gauge",
        "BEP 51 sampler records: cooldowns, streaks and samples in flight.",
        d.sample_known,
    );
    o.one(
        "dht_sample_struck",
        "gauge",
        "Sampler streaks whose short cooldown ended (dht.sample_backoff_escalate).",
        d.sample_struck,
    );
    let name = "dht_sample_streak_events_total";
    o.family(
        name,
        "counter",
        "Sampler streak events (dht.sample_backoff_escalate): started, and each way one ended.",
    );
    for (i, event) in StreakEvent::ALL.iter().enumerate() {
        o.value(
            name,
            &format!("event=\"{}\"", event.as_str()),
            d.sample_streak_events[i],
        );
    }
}

/// CR-0d's restart-proof families (docs/metrics.md).
fn render_restart(o: &mut Out, d: &StatsSnapshot) {
    // CR-0d: why sampling is or isn't running, one label set to 1.
    o.family(
        "dht_sample_suppression_reason",
        "gauge",
        "The restart proof's outcome (1 for the current reason).",
    );
    for r in lodestar_dht::restart::Reason::ALL {
        o.value(
            "dht_sample_suppression_reason",
            &format!("reason=\"{}\"", r.as_str()),
            u64::from(r == d.sample_suppression_reason),
        );
    }
    o.one(
        "dht_restart_obligations_restored",
        "gauge",
        "Restrictions restored from the last clean stop.",
        d.restart_obligations_restored,
    );
    o.one(
        "dht_restart_obligations_pending",
        "gauge",
        "Restored restrictions still cooling.",
        d.restart_obligations_pending,
    );
    o.one(
        "dht_restart_obligations_refused_total",
        "counter",
        "Sample candidates a restored restriction turned away.",
        d.restart_obligations_refused,
    );
    o.one(
        "dht_restart_obligations_honoured_total",
        "counter",
        "Restored restrictions that expired unsampled.",
        d.restart_obligations_honoured,
    );
    o.family(
        "dht_restart_persist_errors_total",
        "counter",
        "Restart-proof write failures, by step.",
    );
    for (step, v) in lodestar_dht::node::PersistStep::ALL
        .iter()
        .zip(d.restart_persist_errors)
    {
        o.value(
            "dht_restart_persist_errors_total",
            &format!("step=\"{}\"", step.as_str()),
            v,
        );
    }
}

/// X-dht-switch-identity: each crawler switch's effective value, as
/// resolved at start ([`crate::config::Dht::switches`]). It never changes
/// while the process runs.
pub fn render_switches(out: &mut String, switches: &crate::config::Switches) {
    let mut o = Out(std::mem::take(out));
    o.family(
        "dht_switch",
        "gauge",
        "Each crawler switch's effective value at start (1 on, 0 off).",
    );
    for (name, on) in switches {
        o.value("dht_switch", &format!("switch=\"{name}\""), u8::from(*on));
    }
    *out = o.0;
}

/// The storage sampler's last values (R-gauges); the scrape reads them
/// and never the filesystem.
pub fn render_storage(out: &mut String, g: &crate::storage::Gauges) {
    let mut o = Out(std::mem::take(out));
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    o.one(
        "store_db_bytes",
        "gauge",
        "Size of the main SQLite file, sampled.",
        get(&g.db_bytes),
    );
    o.one(
        "store_wal_bytes",
        "gauge",
        "Size of the SQLite write-ahead log, sampled; 0 when absent.",
        get(&g.wal_bytes),
    );
    o.one(
        "search_index_bytes",
        "gauge",
        "Size of the search index directory, any rebuild included, sampled.",
        get(&g.index_bytes),
    );
    o.one(
        "storage_sampled_seconds",
        "gauge",
        "Unix time of the last storage sample that read every size; 0 before one.",
        get(&g.sampled_at),
    );
    o.one(
        "storage_sample_errors_total",
        "counter",
        "Storage sizes that couldn't be read; each keeps its last value.",
        get(&g.errors),
    );
    render_memory(&mut o, &g.mem.snapshot());
    *out = o.0;
}

/// The memory attribution gauges (X-mem-gauges), sampled with the storage
/// sizes. Each is left out while absent: the `/proc` ones off Linux, any
/// one that didn't read.
fn render_memory(o: &mut Out, m: &crate::memstats::Snapshot) {
    for (name, help, v) in [
        (
            "mem_mimalloc_committed_bytes",
            "Bytes the Rust allocator (mimalloc) has committed from the OS, sampled.",
            m.mimalloc_committed,
        ),
        (
            "mem_mimalloc_peak_committed_bytes",
            "Most bytes mimalloc has had committed since start, sampled.",
            m.mimalloc_peak_committed,
        ),
        (
            "mem_sqlite_bytes",
            "Bytes SQLite has allocated and not freed (its own count, outside mimalloc), sampled.",
            m.sqlite,
        ),
        (
            "mem_sqlite_highwater_bytes",
            "Most bytes SQLite has had allocated since start, sampled.",
            m.sqlite_highwater,
        ),
        (
            "mem_rss_anon_bytes",
            "Resident anonymous memory (RssAnon), sampled; Linux only.",
            m.rss_anon,
        ),
        (
            "mem_rss_file_bytes",
            "Resident file-backed memory (RssFile), sampled; Linux only.",
            m.rss_file,
        ),
        (
            "mem_anon_huge_bytes",
            "Anonymous memory in transparent huge pages (AnonHugePages), sampled; Linux only.",
            m.anon_huge,
        ),
    ] {
        if let Some(v) = v {
            o.one(name, "gauge", help, v);
        }
    }
    if let Some(counts) = m.anon_mappings {
        o.family(
            "mem_anon_mappings",
            "gauge",
            "Anonymous mappings outside allocator arenas, by size class, sampled; Linux only.",
        );
        for ((_, class), n) in crate::memstats::MAPPING_CLASSES.iter().zip(counts) {
            o.value("mem_anon_mappings", &format!("size=\"{class}\""), n);
        }
    }
}

/// Stored filter rows the engine couldn't read, by kind: rules,
/// `unless` queries and classification rules fail closed; overrides,
/// exceptions and *Always allow* entries are skipped (F-filter-load-
/// fail-closed). Every kind is always rendered, 0 included.
pub fn render_filter(out: &mut String, unreadable: &[lodestar_filter::load::Unreadable]) {
    use lodestar_filter::load::RowKind;
    let mut o = Out(std::mem::take(out));
    o.family(
        "filter_rows_unreadable",
        "gauge",
        "Stored filter rows that no longer read, by kind.",
    );
    for kind in RowKind::ALL {
        let n = unreadable.iter().filter(|u| u.kind == kind).count();
        o.value(
            "filter_rows_unreadable",
            &format!("kind=\"{}\"", kind.as_str()),
            n,
        );
    }
    *out = o.0;
}

/// The search side's in-process caches (R-gauges): the serving index's
/// `file:(…)` id sets and browse tops, and the result cache.
pub fn render_caches(
    out: &mut String,
    index: &lodestar_search::CacheUsage,
    results: &lodestar_search::CacheStats,
) {
    let mut o = Out(std::mem::take(out));
    o.one(
        "search_file_cache_entries",
        "gauge",
        "File-clause id sets cached by the serving index.",
        index.file_set_entries,
    );
    o.one(
        "search_file_cache_bytes",
        "gauge",
        "Bytes the file-clause id sets retain (8 MiB budget).",
        index.file_set_bytes,
    );
    o.one(
        "search_browse_cache_entries",
        "gauge",
        "Per-segment sorted tops cached by the serving index.",
        index.browse_entries,
    );
    o.one(
        "search_browse_cache_bytes",
        "gauge",
        "Estimated bytes of the per-segment sorted tops.",
        index.browse_bytes,
    );
    let kinds = [("search", &results.search), ("facets", &results.facets)];
    o.family(
        "search_result_cache_entries",
        "gauge",
        "Result cache entries, by kind.",
    );
    for (kind, k) in kinds {
        o.value(
            "search_result_cache_entries",
            &format!("kind=\"{kind}\""),
            k.entries,
        );
    }
    o.family(
        "search_result_cache_bytes",
        "gauge",
        "Result cache estimated bytes, by kind.",
    );
    for (kind, k) in kinds {
        o.value(
            "search_result_cache_bytes",
            &format!("kind=\"{kind}\""),
            k.bytes,
        );
    }
    *out = o.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_pipeline::gate::{Excluded, Origin};

    /// X-notify-dispatch: every channel is rendered, 0 included, with the
    /// dispatcher's counts and nothing else.
    #[test]
    fn the_notification_delivery_series() {
        let n = crate::notify_dispatch::DispatchStats::default();
        n.delivered[1].store(3, Ordering::Relaxed);
        n.failed[3].store(2, Ordering::Relaxed);
        n.retries.store(4, Ordering::Relaxed);
        n.empty.store(1, Ordering::Relaxed);
        let mut o = Out(String::new());
        render_notify(&mut o, &n);
        let text = o.0;
        for line in [
            "lodestar_notify_delivered_total{channel=\"ntfy\"} 3",
            "lodestar_notify_delivered_total{channel=\"webhook\"} 0",
            "lodestar_notify_failed_total{channel=\"email\"} 2",
            "lodestar_notify_failed_total{channel=\"discord\"} 0",
            "lodestar_notify_retries_total 4",
            "lodestar_notify_empty_total 1",
            "lodestar_notify_dropped_total 0",
            "lodestar_notify_stale_total 0",
            "lodestar_notify_unset_total 0",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} missing:\n{text}");
        }
    }

    /// X-vpn-bind: the two series exist only with an interface set, and
    /// follow the guard.
    #[test]
    fn the_crawl_interface_series() {
        use lodestar_network_policy::iface::{Down, Guard, Interface, Link};
        let mut o = Out(String::new());
        render_vpn(&mut o, None);
        assert!(o.0.is_empty(), "nothing without an interface");
        let up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let u = up.clone();
        let guard = Guard::with_probe(Interface::parse("wg0").unwrap(), move |_| {
            if u.load(Ordering::SeqCst) {
                Ok(Link::default())
            } else {
                Err(Down::Missing)
            }
        });
        render_vpn(&mut o, Some(&guard));
        assert!(o.0.contains("lodestar_crawl_interface_up 1\n"), "{}", o.0);
        assert!(o.0.contains("lodestar_crawl_interface_trips_total 0\n"));
        assert!(!o.0.contains("wg0"), "never the interface's name");
        up.store(false, Ordering::SeqCst);
        guard.poll();
        let mut o = Out(String::new());
        render_vpn(&mut o, Some(&guard));
        assert!(o.0.contains("lodestar_crawl_interface_up 0\n"), "{}", o.0);
        assert!(o.0.contains("lodestar_crawl_interface_trips_total 1\n"));
    }

    #[test]
    fn the_mmap_cache_gauge_is_labelled_by_index_and_absent_for_a_ram_index() {
        let stats = lodestar_search::IndexStats::default();
        let mut out = String::new();
        render_search(&mut out, 0, &stats, Some([12, 30]), [3, 1]);
        assert!(
            out.contains("# TYPE lodestar_search_mmap_cache_entries gauge\n"),
            "{out}"
        );
        assert!(
            out.contains("lodestar_search_mmap_cache_entries{index=\"main\"} 12\n"),
            "{out}"
        );
        assert!(
            out.contains("lodestar_search_mmap_cache_entries{index=\"files\"} 30\n"),
            "{out}"
        );
        let mut ram = String::new();
        render_search(&mut ram, 0, &stats, None, [0, 0]);
        assert!(!ram.contains("mmap_cache"), "{ram}");
    }

    /// X-index-watermark-guard: the reindex log's gauges render from the
    /// live indexer's last read, each pin only while it holds, and every
    /// family has its row in docs/metrics.md.
    #[test]
    fn the_reindex_log_gauges_render_and_are_documented() {
        let stats = lodestar_search::IndexStats::default();
        let mut none = String::new();
        render_search(&mut none, 0, &stats, None, [0, 0]);
        assert!(!none.contains("reindex_log"), "{none}");
        *stats.reindex_log.lock().unwrap() = Some(lodestar_store::reindex_prune::LogStatus {
            head: 90,
            pruned_through: 40,
            floor: Some(40),
            live: Some(85),
            rebuild: Some(40),
            percolator: None,
            aside: Some(42),
        });
        let mut out = String::new();
        render_search(&mut out, 0, &stats, None, [0, 0]);
        for line in [
            "lodestar_reindex_log_head 90",
            "lodestar_reindex_log_entries 50",
            "lodestar_reindex_log_oldest 41",
            "lodestar_reindex_log_floor 40",
            "# TYPE lodestar_reindex_log_pin gauge",
            "lodestar_reindex_log_pin{by=\"live\"} 85",
            "lodestar_reindex_log_pin{by=\"rebuild\"} 40",
            "lodestar_reindex_log_pin{by=\"aside\"} 42",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
        assert!(!out.contains("percolator"), "{out}");
        // An empty log has no oldest entry.
        *stats.reindex_log.lock().unwrap() = Some(lodestar_store::reindex_prune::LogStatus {
            head: 90,
            pruned_through: 90,
            floor: Some(90),
            live: Some(90),
            rebuild: None,
            percolator: None,
            aside: None,
        });
        let mut empty = String::new();
        render_search(&mut empty, 0, &stats, None, [0, 0]);
        assert!(
            empty.contains("lodestar_reindex_log_entries 0\n"),
            "{empty}"
        );
        assert!(!empty.contains("reindex_log_oldest"), "{empty}");
        let doc = include_str!("../../../docs/metrics.md");
        for family in [
            "reindex_log_head",
            "reindex_log_entries",
            "reindex_log_oldest",
            "reindex_log_floor",
            "reindex_log_pin{by}",
        ] {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{family}`"))),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    #[test]
    fn segments_render_per_index_for_every_index() {
        let stats = lodestar_search::IndexStats::default();
        for mmap in [Some([1, 1]), None] {
            let mut out = String::new();
            render_search(&mut out, 0, &stats, mmap, [7, 2]);
            assert_eq!(
                out.matches("# TYPE lodestar_search_segments gauge\n")
                    .count(),
                1,
                "{out}"
            );
            for line in [
                "lodestar_search_segments{index=\"main\"} 7\n",
                "lodestar_search_segments{index=\"files\"} 2\n",
            ] {
                assert_eq!(out.matches(line).count(), 1, "{line}: {out}");
            }
        }
    }

    /// The memory families, as the storage sampler's gauges render them.
    const MEMORY_FAMILIES: [&str; 7] = [
        "mem_mimalloc_committed_bytes",
        "mem_mimalloc_peak_committed_bytes",
        "mem_sqlite_bytes",
        "mem_sqlite_highwater_bytes",
        "mem_rss_anon_bytes",
        "mem_rss_file_bytes",
        "mem_anon_huge_bytes",
    ];

    #[test]
    fn memory_gauges_render_their_values_and_leave_absent_ones_out() {
        let g = crate::storage::Gauges::default();
        let mut out = String::new();
        render_storage(&mut out, &g);
        assert!(!out.contains("lodestar_mem_"), "nothing sampled: {out}");
        g.mem.store(crate::memstats::Snapshot {
            mimalloc_committed: Some(41_943_040),
            mimalloc_peak_committed: Some(52_428_800),
            sqlite: Some(41_000_000),
            sqlite_highwater: None,
            rss_anon: Some(515_899_392),
            rss_file: Some(0),
            anon_huge: None,
            anon_mappings: Some([3, 2085, 0, 34]),
        });
        let mut out = String::new();
        render_storage(&mut out, &g);
        assert_eq!(
            out.matches("# TYPE lodestar_mem_anon_mappings gauge\n")
                .count(),
            1,
            "{out}"
        );
        for line in [
            "lodestar_mem_anon_mappings{size=\"lt_128k\"} 3\n",
            "lodestar_mem_anon_mappings{size=\"128k_512k\"} 2085\n",
            "lodestar_mem_anon_mappings{size=\"512k_2m\"} 0\n",
            "lodestar_mem_anon_mappings{size=\"ge_2m\"} 34\n",
        ] {
            assert_eq!(out.matches(line).count(), 1, "{line}: {out}");
        }
        for family in MEMORY_FAMILIES {
            let ty = format!("# TYPE lodestar_{family} gauge\n");
            let want = usize::from(
                family != "mem_anon_huge_bytes" && family != "mem_sqlite_highwater_bytes",
            );
            assert_eq!(out.matches(&ty).count(), want, "{family}: {out}");
        }
        for line in [
            "lodestar_mem_mimalloc_committed_bytes 41943040\n",
            "lodestar_mem_mimalloc_peak_committed_bytes 52428800\n",
            "lodestar_mem_sqlite_bytes 41000000\n",
            "lodestar_mem_rss_anon_bytes 515899392\n",
            "lodestar_mem_rss_file_bytes 0\n",
        ] {
            assert_eq!(out.matches(line).count(), 1, "{line}: {out}");
        }
    }

    /// Each new family has its row in docs/metrics.md.
    #[test]
    fn memory_and_segment_families_are_documented() {
        let doc = include_str!("../../../docs/metrics.md");
        for family in MEMORY_FAMILIES
            .iter()
            .chain(&["search_segments", "mem_anon_mappings"])
        {
            let row = format!("| `{family}");
            assert!(
                doc.lines().any(|l| l.starts_with(&row)),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    /// X-capacity-rejection-source: each source renders its own value
    /// under its own label, every source is exported at 0, and the family
    /// has its row in docs/metrics.md.
    #[test]
    fn capacity_rejections_render_by_source() {
        let d = StatsSnapshot {
            peer_capacity_rejections: [3, 5, 7, 11],
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_capacity_sources(&mut o, &d);
        let out = o.0;
        for line in [
            "# TYPE lodestar_dht_peer_capacity_rejections_total counter\n",
            "lodestar_dht_peer_capacity_rejections_total{source=\"final\"} 3\n",
            "lodestar_dht_peer_capacity_rejections_total{source=\"final_coordinated\"} 5\n",
            "lodestar_dht_peer_capacity_rejections_total{source=\"stream\"} 7\n",
            "lodestar_dht_peer_capacity_rejections_total{source=\"stream_coordinated\"} 11\n",
        ] {
            assert_eq!(out.matches(line).count(), 1, "{line}: {out}");
        }
        let mut o = Out(String::new());
        render_capacity_sources(&mut o, &StatsSnapshot::default());
        assert_eq!(o.0.matches("} 0\n").count(), 4, "{}", o.0);
        let doc = include_str!("../../../docs/metrics.md");
        assert!(
            doc.lines()
                .any(|l| l.starts_with("| `dht_peer_capacity_rejections_total{source}`")),
            "docs/metrics.md has no row for dht_peer_capacity_rejections_total"
        );
    }

    /// X-capacity-source-by-pool-reason: each ask renders its own value
    /// under its own `kind` and `class`, all ten are exported at 0 by
    /// default, the family has its row in docs/metrics.md, and the
    /// families it splits keep their rows and labels.
    #[test]
    fn capacity_rejections_render_by_ask() {
        let d = StatsSnapshot {
            peer_capacity_rejections_by_ask: [2, 3, 5, 7, 11, 13, 17, 19, 23, 29],
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_capacity_asks(&mut o, &d);
        let out = o.0;
        let name = "lodestar_dht_peer_capacity_rejections_by_ask_total";
        assert_eq!(out.matches(&format!("# TYPE {name} counter\n")).count(), 1);
        for line in [
            "{kind=\"arrival\",class=\"interactive\"} 2\n",
            "{kind=\"arrival\",class=\"background\"} 3\n",
            "{kind=\"arrival\",class=\"hinted\"} 5\n",
            "{kind=\"retry\",class=\"interactive\"} 7\n",
            "{kind=\"retry\",class=\"background\"} 11\n",
            "{kind=\"retry\",class=\"hinted\"} 13\n",
            "{kind=\"requeue\",class=\"interactive\"} 17\n",
            "{kind=\"requeue\",class=\"background\"} 19\n",
            "{kind=\"requeue\",class=\"hinted\"} 23\n",
            "{kind=\"other\",class=\"none\"} 29\n",
        ] {
            let line = format!("{name}{line}");
            assert_eq!(out.matches(&line).count(), 1, "{line}: {out}");
        }
        assert_eq!(out.matches(&format!("{name}{{")).count(), 10, "{out}");
        let mut o = Out(String::new());
        render_capacity_asks(&mut o, &StatsSnapshot::default());
        assert_eq!(o.0.matches("} 0\n").count(), 10, "{}", o.0);
        let doc = include_str!("../../../docs/metrics.md");
        for row in [
            "| `dht_peer_capacity_rejections_by_ask_total{kind,class}`",
            "| `dht_peer_capacity_rejections_total{source}`",
            "| `dht_peer_rejection_reasons_total{reason}`",
        ] {
            assert!(
                doc.lines().any(|l| l.starts_with(row)),
                "docs/metrics.md has no row {row}"
            );
        }
    }

    /// The doc's tables name series without the `lodestar_` prefix that
    /// `Out` adds; a prefixed table row would be scraped as
    /// `lodestar_lodestar_...`, so it fails here.
    #[test]
    fn doc_table_rows_use_unprefixed_names() {
        let doc = include_str!("../../../docs/metrics.md");
        let bad: Vec<&str> = doc
            .lines()
            .filter(|l| l.starts_with("| `lodestar_"))
            .collect();
        assert!(bad.is_empty(), "prefixed series in tables: {bad:?}");
    }

    /// The verify feeder's families (X-import-verify-refetch) have their
    /// rows in docs/metrics.md.
    #[test]
    fn verify_feed_families_are_documented() {
        let doc = include_str!("../../../docs/metrics.md");
        for family in [
            "verify_feed_queued_total{via}",
            "verify_feed_upgraded_total",
            "verify_feed_lost_total{reason}",
            "verify_feed_in_flight",
            "verify_feed_cursor",
            "verify_feed_max_id",
            "fetch_wanted_lookups",
            "fetch_wanted_lost_total",
        ] {
            let row = format!("| `{family}`");
            assert!(
                doc.lines().any(|l| l.starts_with(&row)),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    /// The pool's held- and reserved-bytes families (X-fetch-pool-bytes,
    /// X-fetch-meta-reserve) and the peers its keys hold (X-fetch-peers-gauge)
    /// have their rows in docs/metrics.md.
    #[test]
    fn held_bytes_families_are_documented() {
        let doc = include_str!("../../../docs/metrics.md");
        for family in [
            "fetch_pending_peers",
            "fetch_held_bytes",
            "fetch_held_full_total",
            "fetch_reserved_bytes",
            "fetch_reserve_timeouts_total",
            "fetch_late_room_timeouts_total",
        ] {
            let row = format!("| `{family}`");
            assert!(
                doc.lines().any(|l| l.starts_with(&row)),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    /// Every slot of the pool's failure array has a label, in index order,
    /// so a new `FailureKind` can't be left out of `/metrics` and
    /// `/api/status`.
    #[test]
    fn failure_labels_cover_every_kind() {
        let p = lodestar_sources::PoolStats::default();
        assert_eq!(FAILURE_KINDS.len(), p.failures.len());
        for (i, f) in p.failures.iter().enumerate() {
            f.store(i as u64 + 1, Ordering::Relaxed);
        }
        for (i, (kind, _)) in FAILURE_KINDS.iter().enumerate() {
            assert_eq!(p.failure_count(*kind), i as u64 + 1, "{kind:?}");
        }
    }

    #[test]
    fn gate_families_render_each_field_on_its_own_line() {
        // Distinct values everywhere, so a swapped field shows.
        let g = GateStats::new(100);
        g.follow();
        for id in 1..=3 {
            g.committed_new(Origin::Network, id, 100, 100);
        }
        // Recovered refetches (B-refetch-funnel), not yet searchable.
        for id in 10..15 {
            g.committed_new(Origin::Recovery, id, 100, 100);
        }
        g.searchable(2, 103);
        // Two more observations, so `_count` differs from the searchable
        // count and from every bucket below `+Inf`.
        g.latency.observe(9_000);
        g.latency.observe(9_001);
        for (i, (reason, _)) in EXCLUDED.iter().enumerate() {
            g.exclude(*reason, 10 + i as u64);
        }
        g.dropped.store(41, Ordering::Relaxed);
        g.backlog_latency.observe(700);
        g.backlog_dropped.store(23, Ordering::Relaxed);
        let mut o = Out(String::new());
        render_gate(&mut o, &g);
        let out = o.0;
        for line in [
            "# TYPE lodestar_metadata_new_verified_total counter",
            "lodestar_metadata_new_verified_total{origin=\"network\"} 3",
            "lodestar_searchable_new_total{origin=\"network\"} 2",
            "lodestar_metadata_new_verified_total{origin=\"recovery\"} 5",
            "lodestar_searchable_new_total{origin=\"recovery\"} 0",
            "lodestar_metadata_excluded_total{reason=\"already_stored\"} 10",
            "lodestar_metadata_excluded_total{reason=\"rediscovered\"} 11",
            "lodestar_metadata_excluded_total{reason=\"filtered\"} 12",
            "lodestar_metadata_excluded_total{reason=\"quarantined\"} 13",
            "lodestar_metadata_excluded_total{reason=\"invalid_metainfo\"} 14",
            "lodestar_metadata_excluded_total{reason=\"failed_verification\"} 15",
            "lodestar_metadata_excluded_total{reason=\"duplicate\"} 16",
            "lodestar_metadata_excluded_total{reason=\"store_failed\"} 17",
            "# TYPE lodestar_discovery_to_searchable_seconds histogram",
            "lodestar_discovery_to_searchable_seconds_bucket{le=\"2\"} 0",
            "lodestar_discovery_to_searchable_seconds_bucket{le=\"5\"} 2",
            "lodestar_discovery_to_searchable_seconds_bucket{le=\"7200\"} 2",
            "lodestar_discovery_to_searchable_seconds_bucket{le=\"+Inf\"} 4",
            "lodestar_discovery_to_searchable_seconds_sum 18007",
            "lodestar_discovery_to_searchable_seconds_count 4",
            "lodestar_discovery_to_searchable_dropped_total 41",
            "# TYPE lodestar_discovery_to_searchable_backlog_seconds histogram",
            "lodestar_discovery_to_searchable_backlog_seconds_bucket{le=\"600\"} 0",
            "lodestar_discovery_to_searchable_backlog_seconds_bucket{le=\"1800\"} 1",
            "lodestar_discovery_to_searchable_backlog_seconds_bucket{le=\"+Inf\"} 1",
            "lodestar_discovery_to_searchable_backlog_seconds_sum 700",
            "lodestar_discovery_to_searchable_backlog_seconds_count 1",
            "# TYPE lodestar_discovery_to_searchable_backlog_dropped_total counter",
            "lodestar_discovery_to_searchable_backlog_dropped_total 23",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
        assert_eq!(g.excluded(Excluded::StoreFailed), 17);
    }

    #[test]
    fn core_rejudge_stalled_gauges_render_their_values() {
        let w = lodestar_pipeline::WriterStats::default();
        w.core_stalled_ranges.store(3, Ordering::Relaxed);
        w.core_stalled_rows.store(70, Ordering::Relaxed);
        let mut o = Out(String::new());
        render_core_rejudge(&mut o, &w);
        let out = o.0;
        for line in [
            "# TYPE lodestar_core_rejudge_stalled_ranges gauge",
            "lodestar_core_rejudge_stalled_ranges 3",
            "# TYPE lodestar_core_rejudge_stalled_rows gauge",
            "lodestar_core_rejudge_stalled_rows 70",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
    }

    #[test]
    fn hot_column_gauges_render_on_their_own() {
        // With scraping off there's no health handle, but the columns
        // (last seen, search) are still held, so their size still shows.
        let hot = HotColumns::new();
        hot.touch(3, 10);
        let mut out = String::new();
        render_hot(&mut out, &hot);
        assert!(
            out.contains(&format!("lodestar_hot_columns_ids {}\n", hot.len())),
            "{out}"
        );
        assert!(out.contains("lodestar_hot_columns_bytes "), "{out}");
    }

    #[test]
    fn the_routing_gauges_render_and_are_documented() {
        let d = StatsSnapshot {
            routing_nodes: 143,
            routing_good_nodes: 0,
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_routing(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_routing_nodes gauge\n",
            "lodestar_dht_routing_nodes 143\n",
            "# TYPE lodestar_dht_routing_good_nodes gauge\n",
            // 0 is a value, not left out: a full table with none good.
            "lodestar_dht_routing_good_nodes 0\n",
        ] {
            assert!(o.0.contains(line), "{line:?} in {}", o.0);
        }
        let doc = include_str!("../../../docs/metrics.md");
        for family in ["dht_routing_nodes", "dht_routing_good_nodes"] {
            let row = format!("| `{family}`");
            assert!(
                doc.lines().any(|l| l.starts_with(&row)),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    /// No series until a query has resolved; then the answered share.
    #[test]
    fn the_reply_ratio_is_left_out_until_a_query_resolves() {
        let mut o = Out(String::new());
        render_reply_ratio(&mut o, &StatsSnapshot::default());
        assert!(!o.0.contains("dht_reply_ratio"), "{}", o.0);

        let d = StatsSnapshot {
            queries_out: 10,
            answered: 3,
            timeouts: 1,
            outstanding: 6,
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_reply_ratio(&mut o, &d);
        assert!(
            o.0.contains("# TYPE lodestar_dht_reply_ratio gauge\n"),
            "{}",
            o.0
        );
        assert!(o.0.contains("lodestar_dht_reply_ratio 0.75\n"), "{}", o.0);
    }

    #[test]
    fn streaming_families_render_each_label_with_its_own_value() {
        let p = lodestar_sources::PoolStats::default();
        let set = |a: &std::sync::atomic::AtomicU64, v| a.store(v, Ordering::Relaxed);
        set(&p.stream_batches, 1);
        set(&p.stream_peers_capped, 2);
        set(&p.stream_terminals[3], 3);
        set(&p.stream_first_fetch_millis, 4_500);
        set(&p.stream_first_fetches, 5);
        let mut d = StatsSnapshot {
            peer_stream_batches: 6,
            peer_stream_backpressure: 7,
            peer_stream_seen_full: 8,
            peer_stream_first_batch_millis: 1_250,
            peer_stream_first_batches: 9,
            ..StatsSnapshot::default()
        };
        d.peer_stream_terminals[1] = 10;
        let mut o = Out(String::new());
        render_stream_pool(&mut o, &p);
        render_stream_dht(&mut o, &d);
        for line in [
            "# TYPE lodestar_fetch_stream_batches_total counter",
            "lodestar_fetch_stream_batches_total 1",
            "lodestar_fetch_stream_peers_capped_total 2",
            "lodestar_fetch_stream_terminals_total{kind=\"source_failed\"} 3",
            "lodestar_fetch_stream_terminals_total{kind=\"complete\"} 0",
            "lodestar_fetch_stream_first_fetch_seconds_total 4.500",
            "lodestar_fetch_stream_first_fetches_total 5",
            "lodestar_dht_peer_stream_batches_total 6",
            "lodestar_dht_peer_stream_backpressure_total 7",
            "lodestar_dht_peer_stream_seen_full_total 8",
            "lodestar_dht_peer_stream_terminals_total{kind=\"deadline\"} 10",
            "lodestar_dht_peer_stream_terminals_total{kind=\"cancelled\"} 0",
            "lodestar_dht_peer_stream_first_batch_seconds_total 1.250",
            "lodestar_dht_peer_stream_first_batches_total 9",
        ] {
            assert!(
                o.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                o.0
            );
        }
        assert_eq!(
            o.0.lines()
                .filter(|l| l.contains("terminals_total{"))
                .count(),
            7
        );
    }

    /// CR-SOFT-TIMEOUT: both counters render with their values, as
    /// counters, and each has its row in docs/metrics.md.
    #[test]
    fn the_soft_timeout_counters_render_and_are_documented() {
        let d = StatsSnapshot {
            soft_timeouts: 5,
            soft_timeout_late: 2,
            ..Default::default()
        };
        let mut o = Out(String::new());
        render_soft_timeout(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_soft_timeouts_total counter",
            "lodestar_dht_soft_timeouts_total 5",
            "# TYPE lodestar_dht_soft_timeout_late_replies_total counter",
            "lodestar_dht_soft_timeout_late_replies_total 2",
        ] {
            assert!(o.0.lines().any(|l| l == line), "{line} missing:\n{}", o.0);
        }
        let doc = include_str!("../../../docs/metrics.md");
        for name in [
            "dht_soft_timeouts_total",
            "dht_soft_timeout_late_replies_total",
        ] {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{name}` |"))),
                "{name} has no row in docs/metrics.md"
            );
        }
    }

    #[test]
    fn the_lookup_ledger_renders_every_series_with_fixed_labels() {
        use lodestar_dht::node::{
            FIRST_VALUES_MS, HintOutcome, HistogramSnapshot, LedgerEnd, QueryPurpose,
            VALUES_BUCKETS,
        };
        let mut d = StatsSnapshot::default();
        let l = &mut d.ledger;
        l.ended[LedgerEnd::Deadline as usize] = 3;
        l.residence_millis[LedgerEnd::Deadline as usize] = 75_000;
        l.ended[LedgerEnd::Values as usize] = 2;
        l.queries[QueryPurpose::Hint as usize] = 4;
        l.first_values = HistogramSnapshot {
            bounds: FIRST_VALUES_MS,
            cumulative: [0, 1, 1, 1, 1, 1, 1, 1, 2],
            count: 2,
            sum: 21_000,
        };
        l.without_values = 3;
        l.values = HistogramSnapshot {
            bounds: VALUES_BUCKETS,
            cumulative: [3, 3, 3, 4, 4, 4, 4, 5],
            count: 5,
            sum: 70,
        };
        l.hint_outcomes[HintOutcome::GuardSkipped as usize] = 6;
        l.slots_occupied = 7;
        l.queued = 2;
        l.slots_capacity = 32;
        let mut o = Out(String::new());
        render_ledger(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_lookup_ended_total counter",
            "lodestar_dht_lookup_ended_total{reason=\"deadline\"} 3",
            "lodestar_dht_lookup_ended_total{reason=\"values\"} 2",
            "lodestar_dht_lookup_ended_total{reason=\"shutdown\"} 0",
            "lodestar_dht_lookup_ended_total{reason=\"enough_values\"} 0",
            "lodestar_dht_lookup_residence_seconds_total{reason=\"deadline\"} 75.000",
            "lodestar_dht_lookup_residence_seconds_total{reason=\"query_cap\"} 0.000",
            "lodestar_dht_queries_sent_total{purpose=\"hint\"} 4",
            "lodestar_dht_queries_sent_total{purpose=\"peer_lookup\"} 0",
            "# TYPE lodestar_dht_lookup_first_values_seconds histogram",
            "lodestar_dht_lookup_first_values_seconds_bucket{le=\"0.5\"} 0",
            "lodestar_dht_lookup_first_values_seconds_bucket{le=\"1\"} 1",
            "lodestar_dht_lookup_first_values_seconds_bucket{le=\"25\"} 2",
            "lodestar_dht_lookup_first_values_seconds_bucket{le=\"+Inf\"} 2",
            "lodestar_dht_lookup_first_values_seconds_sum 21.000",
            "lodestar_dht_lookup_first_values_seconds_count 2",
            "lodestar_dht_lookup_without_values_total 3",
            "# TYPE lodestar_dht_lookup_values histogram",
            "lodestar_dht_lookup_values_bucket{le=\"0\"} 3",
            "lodestar_dht_lookup_values_bucket{le=\"64\"} 5",
            "lodestar_dht_lookup_values_bucket{le=\"+Inf\"} 5",
            "lodestar_dht_lookup_values_sum 70",
            "lodestar_dht_lookup_values_count 5",
            "lodestar_dht_hint_outcomes_total{outcome=\"guard_skipped\"} 6",
            "lodestar_dht_hint_outcomes_total{outcome=\"unanswered\"} 0",
            "# TYPE lodestar_dht_lookup_slots_occupied gauge",
            "lodestar_dht_lookup_slots_occupied 7",
            "# TYPE lodestar_dht_lookup_queued gauge",
            "lodestar_dht_lookup_queued 2",
            "lodestar_dht_lookup_slots_capacity 32",
        ] {
            assert!(
                o.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                o.0
            );
        }
        let count = |p: &str| o.0.lines().filter(|l| l.starts_with(p)).count();
        assert_eq!(
            count("lodestar_dht_lookup_ended_total{"),
            LedgerEnd::ALL.len()
        );
        assert_eq!(
            count("lodestar_dht_queries_sent_total{"),
            QueryPurpose::ALL.len()
        );
        assert_eq!(
            count("lodestar_dht_hint_outcomes_total{"),
            HintOutcome::ALL.len()
        );
        assert_eq!(
            count("lodestar_dht_lookup_first_values_seconds_bucket{"),
            FIRST_VALUES_MS.len() + 1
        );
        // Each family it renders has its row in docs/metrics.md.
        let doc = include_str!("../../../docs/metrics.md");
        let families: Vec<_> =
            o.0.lines()
                .filter_map(|l| l.strip_prefix("# TYPE lodestar_"))
                .filter_map(|l| l.split(' ').next())
                .collect();
        assert_eq!(families.len(), 10);
        for family in families {
            let row = format!("| `{family}");
            assert!(
                doc.lines().any(|l| l.starts_with(&row)),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    #[test]
    fn the_switch_gauge_renders_each_effective_value() {
        // Defaults, with `utp` turned off by the environment.
        let env = |k: &str| (k == "LODESTAR_DHT_UTP").then(|| "false".to_string());
        let c = crate::config::Config::load(None, env).unwrap();
        let mut body = String::new();
        render_switches(&mut body, &c.dht.switches());
        assert!(body.starts_with(
            "# HELP lodestar_dht_switch Each crawler switch's effective value at start (1 on, 0 off).\n\
             # TYPE lodestar_dht_switch gauge\n"
        ));
        for line in [
            "lodestar_dht_switch{switch=\"utp\"} 0",
            "lodestar_dht_switch{switch=\"safe_restart\"} 1",
            "lodestar_dht_switch{switch=\"route_backoff\"} 0",
            "lodestar_dht_switch{switch=\"coordinated_admission\"} 1",
        ] {
            assert!(
                body.lines().any(|l| l == line),
                "missing {line:?} in\n{body}"
            );
        }
        let series = body
            .lines()
            .filter(|l| l.starts_with("lodestar_dht_switch{"));
        assert_eq!(series.count(), 13);
        // It appends to what's already rendered.
        let mut body = String::from("x\n");
        render_switches(&mut body, &c.dht.switches());
        assert!(body.starts_with("x\n# HELP lodestar_dht_switch "));
        let doc = include_str!("../../../docs/metrics.md");
        assert!(doc.lines().any(|l| l.starts_with("| `dht_switch{switch}`")));
    }

    #[test]
    fn admission_families_render_each_label_with_its_own_value() {
        let p = lodestar_sources::PoolStats::default();
        let set = |a: &std::sync::atomic::AtomicU64, v| a.store(v, Ordering::Relaxed);
        set(&p.admission_waits[2], 3);
        set(&p.admission_wait_cancelled[1], 4);
        set(&p.admission_wakeups, 5);
        set(&p.admission_grants[1][0], 6);
        set(&p.admission_grants[2][1], 7);
        set(&p.admission_refusals[1], 8);
        set(&p.admission_holds, 9);
        set(&p.admission_permit_returns[2], 10);
        set(&p.admission_waiters, 11);
        set(&p.admission_permits_in_use, 12);
        set(&p.admission_oldest_wait_secs, 99);
        set(&p.admission_backlog, 1);
        set(&p.admission_backlog_entered, 98);
        set(&p.admission_backlog_secs, 97);
        let mut d = StatsSnapshot::default();
        d.peer_permit_returns[2] = 13;
        d.peer_permit_returns[6] = 14;
        let mut o = Out(String::new());
        set(&p.admission_grants[0][2], 15);
        set(&p.hint_keys, 16);
        set(&p.hint_t1_left[1], 17);
        set(&p.hint_t1_waiting, 18);
        render_admission(&mut o, &p);
        render_hint_first_pool(&mut o, &p);
        render_permit_returns(&mut o, &d);
        let out = o.0;
        let mut d = StatsSnapshot {
            peer_lookup_millis: 2_500,
            peer_lookups_answered: 10,
            hints_captured: 1,
            hints_expired: 9,
            hint_queries: 2,
            hint_useful: 3,
            hint_guard_skips: 4,
            hints_held: 5,
            hint_guard_entries: 6,
            ..StatsSnapshot::default()
        };
        d.hint_capture_rejected[3] = 7;
        d.hint_fallbacks[5] = 8;
        d.hint_first_marked = 11;
        d.hint_first_skipped[1] = 12;
        let mut h = Out(String::new());
        render_hints(&mut h, &d);
        for line in [
            "lodestar_dht_peer_lookup_seconds_total 2.500",
            "lodestar_dht_peer_lookups_answered_total 10",
            "lodestar_dht_hints_captured_total 1",
            "lodestar_dht_hints_expired_total 9",
            "lodestar_dht_hint_capture_rejected_total{reason=\"full\"} 7",
            "lodestar_dht_hint_capture_rejected_total{reason=\"invalid\"} 0",
            "lodestar_dht_hint_queries_total 2",
            "lodestar_dht_hint_fallbacks_total{reason=\"guard_full\"} 8",
            "lodestar_dht_hint_fallbacks_total{reason=\"send_failed\"} 0",
            "lodestar_dht_hint_useful_total 3",
            "lodestar_dht_hint_guard_skips_total 4",
            "# TYPE lodestar_dht_hints_held gauge",
            "lodestar_dht_hints_held 5",
            "lodestar_dht_hint_guard_entries 6",
            "lodestar_dht_hint_first_marked_total 11",
            "lodestar_dht_hint_first_skipped_total{reason=\"full\"} 12",
            "lodestar_dht_hint_first_skipped_total{reason=\"responder\"} 0",
        ] {
            assert!(
                h.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                h.0
            );
        }
        assert_eq!(
            h.0.lines()
                .filter(|l| l.contains("fallbacks_total{"))
                .count(),
            7
        );
        for line in [
            "# TYPE lodestar_fetch_admission_waits_total counter",
            "lodestar_fetch_admission_waits_total{kind=\"requeue\"} 3",
            "lodestar_fetch_admission_waits_total{kind=\"arrival\"} 0",
            "lodestar_fetch_admission_wait_cancelled_total{reason=\"peers\"} 4",
            "lodestar_fetch_admission_wakeups_total 5",
            "lodestar_fetch_admission_grants_total{kind=\"retry\",class=\"interactive\"} 6",
            "lodestar_fetch_admission_grants_total{kind=\"requeue\",class=\"background\"} 7",
            "lodestar_fetch_admission_refusals_total{reason=\"unacknowledged\"} 8",
            "lodestar_fetch_admission_holds_total 9",
            "lodestar_fetch_admission_permit_returns_total{boundary=\"unused\"} 10",
            "# TYPE lodestar_fetch_admission_waiters gauge",
            "lodestar_fetch_admission_waiters 11",
            "lodestar_fetch_admission_permits_in_use 12",
            "# TYPE lodestar_fetch_admission_oldest_wait_seconds gauge",
            "lodestar_fetch_admission_oldest_wait_seconds 99",
            "# TYPE lodestar_fetch_admission_backlog gauge",
            "lodestar_fetch_admission_backlog 1",
            "# TYPE lodestar_fetch_admission_backlog_entered_total counter",
            "lodestar_fetch_admission_backlog_entered_total 98",
            "# TYPE lodestar_fetch_admission_backlog_seconds_total counter",
            "lodestar_fetch_admission_backlog_seconds_total 97",
            "lodestar_dht_peer_permit_returns_total{boundary=\"cancelled_active\"} 13",
            "lodestar_dht_peer_permit_returns_total{boundary=\"handoff_failed\"} 14",
            "lodestar_dht_peer_permit_returns_total{boundary=\"completed\"} 0",
            "lodestar_fetch_admission_grants_total{kind=\"arrival\",class=\"hinted\"} 15",
            "lodestar_fetch_hint_keys_total 16",
            "lodestar_fetch_hint_t1_left_total{reason=\"aged\"} 17",
            "lodestar_fetch_hint_t1_left_total{reason=\"full\"} 0",
            "# TYPE lodestar_fetch_hint_t1_waiting gauge",
            "lodestar_fetch_hint_t1_waiting 18",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
        assert_eq!(
            out.lines()
                .filter(|l| l.starts_with("lodestar_fetch_admission_grants_total{"))
                .count(),
            9
        );
    }

    #[test]
    fn restart_families_render_one_reason_and_each_step() {
        let mut d = StatsSnapshot {
            sample_suppression_reason: lodestar_dht::restart::Reason::Resumed,
            restart_obligations_restored: 7,
            restart_obligations_pending: 5,
            restart_obligations_refused: 3,
            restart_obligations_honoured: 2,
            ..StatsSnapshot::default()
        };
        d.restart_persist_errors[4] = 9;
        let mut o = Out(String::new());
        render_restart(&mut o, &d);
        let out = o.0;
        for line in [
            "# TYPE lodestar_dht_sample_suppression_reason gauge",
            "lodestar_dht_sample_suppression_reason{reason=\"resumed\"} 1",
            "lodestar_dht_sample_suppression_reason{reason=\"first_start\"} 0",
            "lodestar_dht_restart_obligations_restored 7",
            "lodestar_dht_restart_obligations_pending 5",
            "lodestar_dht_restart_obligations_refused_total 3",
            "lodestar_dht_restart_obligations_honoured_total 2",
            "lodestar_dht_restart_persist_errors_total{step=\"snapshot\"} 9",
            "lodestar_dht_restart_persist_errors_total{step=\"lock\"} 0",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
        let ones = out
            .lines()
            .filter(|l| {
                l.starts_with("lodestar_dht_sample_suppression_reason{") && l.ends_with(" 1")
            })
            .count();
        assert_eq!(ones, 1, "exactly one reason is set");
    }

    #[test]
    fn storage_and_cache_families_render_once() {
        let g = crate::storage::Gauges::default();
        g.db_bytes.store(4096, Ordering::Relaxed);
        g.wal_bytes.store(0, Ordering::Relaxed);
        g.errors.store(2, Ordering::Relaxed);
        let usage = lodestar_search::CacheUsage {
            file_set_entries: 3,
            file_set_bytes: 1024,
            browse_entries: 5,
            browse_bytes: 640,
        };
        let mut results = lodestar_search::CacheStats::default();
        results.facets.bytes = 77;
        let mut out = String::new();
        render_storage(&mut out, &g);
        render_caches(&mut out, &usage, &results);
        for (family, kind) in [
            ("store_db_bytes", "gauge"),
            ("store_wal_bytes", "gauge"),
            ("search_index_bytes", "gauge"),
            ("storage_sampled_seconds", "gauge"),
            ("storage_sample_errors_total", "counter"),
            ("search_file_cache_entries", "gauge"),
            ("search_file_cache_bytes", "gauge"),
            ("search_browse_cache_entries", "gauge"),
            ("search_browse_cache_bytes", "gauge"),
            ("search_result_cache_entries", "gauge"),
            ("search_result_cache_bytes", "gauge"),
        ] {
            let ty = format!("# TYPE lodestar_{family} {kind}\n");
            assert_eq!(out.matches(&ty).count(), 1, "{family}: {out}");
        }
        for line in [
            "lodestar_store_db_bytes 4096\n",
            "lodestar_store_wal_bytes 0\n",
            "lodestar_storage_sample_errors_total 2\n",
            "lodestar_search_file_cache_bytes 1024\n",
            "lodestar_search_browse_cache_entries 5\n",
            "lodestar_search_browse_cache_bytes 640\n",
            "lodestar_search_result_cache_bytes{kind=\"facets\"} 77\n",
            "lodestar_search_result_cache_entries{kind=\"search\"} 0\n",
        ] {
            assert_eq!(out.matches(line).count(), 1, "{line}: {out}");
        }
        // Not duplicated: the have-filter and hot columns render elsewhere.
        assert!(!out.contains("have_bytes") && !out.contains("hot_columns"));
    }

    /// X-sample-cooling-metric: every reason renders with its own value,
    /// the failures counter renders, and both families have their rows in
    /// docs/metrics.md.
    #[test]
    fn sample_cooling_reasons_render_each_reason_and_are_documented() {
        let d = StatsSnapshot {
            sample_cooling_reason: [1, 2, 3, 4, 5, 6, 7],
            sample_failures: 42,
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_sample_cooling(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_sample_cooling_reason gauge",
            "lodestar_dht_sample_cooling_reason{reason=\"interval\"} 1",
            "lodestar_dht_sample_cooling_reason{reason=\"unsupported\"} 2",
            "lodestar_dht_sample_cooling_reason{reason=\"timeout\"} 3",
            "lodestar_dht_sample_cooling_reason{reason=\"error\"} 4",
            "lodestar_dht_sample_cooling_reason{reason=\"first_failure\"} 5",
            "lodestar_dht_sample_cooling_reason{reason=\"restored\"} 6",
            "lodestar_dht_sample_cooling_reason{reason=\"sealed\"} 7",
            "# TYPE lodestar_dht_sample_failures_total counter",
            "lodestar_dht_sample_failures_total 42",
        ] {
            assert!(
                o.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                o.0
            );
        }
        // Exactly the seven reasons, so a new one can't go unrendered.
        assert_eq!(
            o.0.lines()
                .filter(|l| l.starts_with("lodestar_dht_sample_cooling_reason{"))
                .count(),
            lodestar_dht::node::CoolingReason::ALL.len()
        );
        let doc = include_str!("../../../docs/metrics.md");
        for family in ["dht_sample_cooling_reason", "dht_sample_failures_total"] {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{family}"))),
                "docs/metrics.md has no row for {family}"
            );
        }
        let row = doc
            .lines()
            .find(|l| l.starts_with("| `dht_sample_cooling_reason"))
            .expect("the reason row");
        for reason in lodestar_dht::node::CoolingReason::ALL {
            assert!(
                row.contains(&format!("`{}`", reason.as_str())),
                "docs/metrics.md doesn't name the reason {}",
                reason.as_str()
            );
        }
    }

    /// X-sampler-cooldown-split: the counter and gauge render their values
    /// and have their rows in docs/metrics.md.
    #[test]
    fn sampler_full_seconds_renders_and_is_documented() {
        let d = StatsSnapshot {
            sample_full_seconds: 4321,
            sample_spill_slots: 77,
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_sampler_full(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_sample_full_seconds_total counter",
            "lodestar_dht_sample_full_seconds_total 4321",
            "# TYPE lodestar_dht_sample_spill_slots gauge",
            "lodestar_dht_sample_spill_slots 77",
        ] {
            assert!(
                o.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                o.0
            );
        }
        let doc = include_str!("../../../docs/metrics.md");
        for family in ["dht_sample_full_seconds_total", "dht_sample_spill_slots"] {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{family}`"))),
                "docs/metrics.md has no row for {family}"
            );
        }
    }

    /// X-sampler-streak-metrics: both gauges and every event render their
    /// own value, every event is exported at 0, and each family has its
    /// row in docs/metrics.md, the event row naming every label.
    #[test]
    fn sampler_streaks_render_each_event_and_are_documented() {
        use lodestar_dht::node::StreakEvent;
        let d = StatsSnapshot {
            sample_known: 85_123,
            sample_struck: 84_000,
            sample_streak_events: [11, 12, 13, 14, 15, 16, 17],
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_sampler_streaks(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_sample_known gauge",
            "lodestar_dht_sample_known 85123",
            "# TYPE lodestar_dht_sample_struck gauge",
            "lodestar_dht_sample_struck 84000",
            "# TYPE lodestar_dht_sample_streak_events_total counter",
            "lodestar_dht_sample_streak_events_total{event=\"started\"} 11",
            "lodestar_dht_sample_streak_events_total{event=\"escalated\"} 12",
            "lodestar_dht_sample_streak_events_total{event=\"answered\"} 13",
            "lodestar_dht_sample_streak_events_total{event=\"expired\"} 14",
            "lodestar_dht_sample_streak_events_total{event=\"spilled\"} 15",
            "lodestar_dht_sample_streak_events_total{event=\"sealed\"} 16",
            "lodestar_dht_sample_streak_events_total{event=\"dropped\"} 17",
        ] {
            assert_eq!(
                o.0.lines().filter(|l| *l == line).count(),
                1,
                "{line:?} once in\n{}",
                o.0
            );
        }
        // Exactly the seven events, so a new one can't go unrendered.
        assert_eq!(
            o.0.lines()
                .filter(|l| l.starts_with("lodestar_dht_sample_streak_events_total{"))
                .count(),
            StreakEvent::ALL.len()
        );
        let mut o = Out(String::new());
        render_sampler_streaks(&mut o, &StatsSnapshot::default());
        assert_eq!(
            o.0.lines().filter(|l| l.ends_with("} 0")).count(),
            StreakEvent::ALL.len(),
            "{}",
            o.0
        );
        let doc = include_str!("../../../docs/metrics.md");
        for family in [
            "dht_sample_known`",
            "dht_sample_struck`",
            "dht_sample_streak_events_total{event}`",
        ] {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{family}"))),
                "docs/metrics.md has no row for {family}"
            );
        }
        let row = doc
            .lines()
            .find(|l| l.starts_with("| `dht_sample_streak_events_total"))
            .expect("the event row");
        for event in StreakEvent::ALL {
            assert!(
                row.contains(&format!("`{}`", event.as_str())),
                "docs/metrics.md doesn't name the event {}",
                event.as_str()
            );
        }
    }

    #[test]
    fn target_prefix_families_render_each_kind_with_its_own_value() {
        let d = StatsSnapshot {
            target_novel_nodes: [1, 2],
            target_prefix_queries: [3, 4],
            target_prefix_cycles: 5,
            samples_sent: 6,
            ..StatsSnapshot::default()
        };
        let mut o = Out(String::new());
        render_target_prefixes(&mut o, &d);
        for line in [
            "# TYPE lodestar_dht_target_novel_nodes_total counter",
            "lodestar_dht_target_novel_nodes_total{kind=\"explore\"} 1",
            "lodestar_dht_target_novel_nodes_total{kind=\"sample\"} 2",
            "lodestar_dht_target_prefix_queries_total{kind=\"explore\"} 3",
            "lodestar_dht_target_prefix_queries_total{kind=\"sample\"} 4",
            "lodestar_dht_target_prefix_cycles_total 5",
            "lodestar_dht_sample_sent_total 6",
        ] {
            assert!(
                o.0.lines().any(|l| l == line),
                "missing {line:?} in\n{}",
                o.0
            );
        }
    }

    #[test]
    fn unreadable_filter_rows_render_by_kind() {
        use lodestar_filter::load::{RowKind, Unreadable};
        let mut out = String::new();
        let row = |kind, id| Unreadable {
            kind,
            id,
            since: 0,
            fails_closed: false,
        };
        render_filter(
            &mut out,
            &[
                row(RowKind::Rule, 1),
                row(RowKind::Rule, 2),
                row(RowKind::Allow, 3),
            ],
        );
        assert!(out.contains("# TYPE lodestar_filter_rows_unreadable gauge"));
        assert!(out.contains("lodestar_filter_rows_unreadable{kind=\"rule\"} 2"));
        assert!(out.contains("lodestar_filter_rows_unreadable{kind=\"allow\"} 1"));
        assert!(out.contains("lodestar_filter_rows_unreadable{kind=\"class_rule\"} 0"));
    }

    #[test]
    fn egress_series_render_per_running_plugin() {
        use lodestar_sources::{
            Consent, DownReason, EgressCounters, EgressStatus, Kind, Manifest, Network, Policy,
            Priority, Risk, RouteKind, RouteState,
        };
        static M: Manifest = Manifest {
            id: "feed",
            name: "Feed",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::Low,
            consent: Consent::None,
            default_priority: Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        };
        let status =
            |plugin: &'static str, route, state, egress: bool| lodestar_pipeline::SourceStatus {
                id: lodestar_store::SourceId::new(0).unwrap(),
                plugin,
                name: plugin,
                running: egress,
                enabled: egress,
                turned_off: false,
                dropped: 0,
                manifest: M.clone(),
                priority: Priority::Normal,
                last_error: None,
                policy: Policy::STRICT,
                egress: egress.then(|| lodestar_pipeline::EgressLive {
                    status: EgressStatus {
                        plugin: plugin.into(),
                        route,
                        state,
                        counters: EgressCounters {
                            kill_switch_refusals: 3,
                            trips: 1,
                            ..EgressCounters::default()
                        },
                        notice: None,
                    },
                    route: None,
                    setting: Ok(lodestar_pipeline::control::EgressSetting::Direct),
                }),
                auto_dns: lodestar_sources::SocksDns::Proxy,
                config_editable: false,
                plugin_health: lodestar_sources::PluginHealth::NONE,
            };
        let mut o = Out(String::new());
        render_egress(
            &mut o,
            &[
                status(
                    "feed",
                    RouteKind::Socks5,
                    RouteState::Down(DownReason::ProxyUnreachable),
                    true,
                ),
                status("dht", RouteKind::Direct, RouteState::Up, true),
                status("off", RouteKind::Direct, RouteState::Unchecked, false),
            ],
        );
        let out = o.0;
        assert!(out.contains("lodestar_source_egress_up{plugin=\"feed\",route=\"socks5\"} 0\n"));
        assert!(out.contains("lodestar_source_egress_up{plugin=\"dht\",route=\"direct\"} 1\n"));
        assert!(out.contains(
            "lodestar_source_egress_requests_total{plugin=\"feed\",outcome=\"kill_switch_refused\"} 3\n"
        ));
        assert!(out.contains("lodestar_source_egress_trips_total{plugin=\"feed\"} 1\n"));
        assert!(!out.contains("plugin=\"off\""));
        assert!(out.contains("# TYPE lodestar_source_egress_requests_total counter"));
    }
}
