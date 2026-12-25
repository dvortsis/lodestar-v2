//! Sources: the plugin API and the crawl scheduler (architecture §18).
//!
//! Every way Lodestar learns about torrents is a source plugin (§18.1):
//! the Mainline DHT is plugin #1, and importers, feeds and overlay
//! networks follow on the same contract. Keys from every source meet in
//! one shared metadata-fetch pool (§18.4), scheduled fairly per source
//! under global hard caps.

pub mod claims;
pub mod consent;
pub mod egress;
pub mod enrich;
mod funnel;
pub mod health;
pub mod http;
pub mod identify;
mod manifest;
pub mod parse;
mod plugin;
pub mod pool;
pub mod state;
pub mod terms;
pub mod testing;
pub mod ws;

pub use claims::{ClaimedFile, Claims, Confidence, ExternalId, Provenance};
pub use egress::{
    DownReason, Egress, EgressCounters, EgressCredentials, EgressFactory, EgressStatus, Endpoints,
    PluginEgress, ProxySpec, RouteKind, RouteState, SocksDns,
};
pub use funnel::{Funnel, FunnelCounts, Loss, Stage};
pub use health::{PluginHealth, Probe, Report};
pub use http::{Client, Fetch, HostLimiter, HostState, HttpError, NoEgress, Request, Response};
pub use manifest::{
    Backoff, Caps, Consent, Distribution, EMPTY_SCHEMA, Endpoint, HostRate, Kind, Limits, Manifest,
    Network, Policy, Priority, Risk, Schedule, UserLimits, Window, floors,
};
pub use plugin::{
    BoxFuture, Charged, ClaimsLane, Closed, ConfigRefusal, Discovery, Emitter, Found, Kit,
    LookupSession, PeerRequest, PluginError, SessionAdmission, Shutdown, SourceCtx, SourcePlugin,
    Terminal,
};
pub use pool::{
    DialGate, FetchedKey, Fetcher, IpCap, Outside, PeerIpCap, PeerWireFetcher, PoolConfig,
    PoolHandle, PoolIo, PoolStats,
};
pub use state::{MemoryState, PluginState, StateError};
pub use ws::{NoWs, Reconnect, Roots, WsConnect, WsError, WsLimits, WsMessage, WsStream};
