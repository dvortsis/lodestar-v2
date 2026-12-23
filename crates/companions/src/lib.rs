//! Lodestar's companion manager core (architecture §13 `crates/companions/`,
//! §18.10; plan `docs/plan/2026-11-06-v06-companions.md`).
//!
//! - [`adapter`]: the detection, health and configuration traits each
//!   companion's adapter implements.
//! - [`catalogue`]: the compiled-in companion catalogue, its strict format
//!   and validation, and the trust root (owner §2.46, cq1 (a)).
//! - [`compose`] and [`unraid`]: a companion's compose service and its
//!   filled Unraid template, from the catalogue and the closed inputs
//!   (CMP-7).
//! - [`credentials`]: companion credentials, generated, sealed in
//!   `settings` rows, resealed on key rotation (CMP-3).
//! - [`config_files`]: `qBittorrent.conf` and Prowlarr's `config.xml`,
//!   written before first start with the credential and a loopback bind
//!   (CMP-3).
//! - [`configure`]: configuring qBittorrent and Prowlarr through their own
//!   APIs, plan then apply, with consent, and Lodestar's own settings
//!   through a [`configure::ConfigSink`] (CMP-8b).
//! - [`detect`]: finding qBittorrent, Prowlarr and gluetun on fixed
//!   targets or a URL you enter, and their health, through the SSRF guard
//!   (CMP-8a).
//! - [`flaresolverr`]: FlareSolverr, opt-in only: its detection and
//!   health, and Prowlarr's indexer proxy once you switch it on (CMP-12,
//!   owner §2.47, Q21).
//! - [`fetch`] and [`verify`]: a pinned artifact's download through the
//!   entry's host allowlist, and its size, SHA-256 and upstream signature
//!   checks (CMP-1).
//! - [`inputs`]: the closed, validated values generated compose services
//!   and Unraid templates are built from, and the shared [`CompanionId`]
//!   and [`Version`].
//! - [`manager`] and [`state`]: installing, updating and removing a
//!   managed companion as one journalled state machine, recovery at
//!   start-up, and the snapshot CMP-10 reads (CMP-5).
//! - [`requires`]: which source plugins need which companion (CMP-10).
//! - [`supervise`]: starting, restarting, health-checking and stopping
//!   managed companions, their redacted log rings, and orphan cleanup
//!   (CMP-4a).
//!
//! - [`windows_qbittorrent`]: qBittorrent's guided install on Windows, its
//!   pinned-version gate and Windows save paths (CMP-11, owner cq4).
//!
//! Later CMP slices add their modules here, one `mod` line each.

pub mod adapter;
pub mod catalogue;
pub mod compose;
pub mod config_files;
pub mod configure;
pub mod credentials;
pub mod detect;
pub mod extract;
pub mod fetch;
pub mod flaresolverr;
pub mod guided;
pub mod inputs;
pub mod layout;
pub mod log_events;
pub mod login_ask;
pub mod loopback;
pub mod manager;
pub mod requires;
pub mod sandbox_record;
pub mod state;
pub mod supervise;
pub mod unraid;
pub mod verify;
pub mod watch;
pub mod windows_qbittorrent;

pub use catalogue::{Catalogue, CatalogueError, Entry, NotAvailable, builtin};
pub use inputs::{CompanionId, Version};
