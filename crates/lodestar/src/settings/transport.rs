//! Fetch transport: how metadata fetches reach peers. Stored only: they
//! change nothing but what's saved, the app's screens leave them out
//! (`INERT` in `shell/screens.ts`), and `lodestar settings` says that
//! nothing uses them (`unused` in `cli/settings.rs`). Whether fetches use
//! uTP is the CR-4 switch `dht.utp`, on by default since CR-COMB, not these
//! (a saved value would override its variable); see
//! docs/decisions/2026-11-02-CR-4.md.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Field, Section};
use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    /// Fetch metadata over uTP (BEP 29) as well as TCP.
    pub utp: bool,
    /// When a uTP connection fails, try the peer over TCP.
    pub fallback_to_tcp: bool,
}

impl Default for Transport {
    fn default() -> Self {
        Transport {
            utp: false,
            fallback_to_tcp: true,
        }
    }
}

impl Section for Transport {
    const SECTION: &'static str = "transport";
    const FIELDS: &'static [Field] = &[
        Field::new("utp").restart().group("transport").keywords(),
        Field::new("fallback_to_tcp")
            .restart()
            .group("transport")
            .advanced(),
    ];

    /// No `config.toml` key backs these yet.
    fn from_config(_: &Config) -> Self {
        Transport::default()
    }

    fn apply(&self, _: &str, _: &mut Config) {}
}
