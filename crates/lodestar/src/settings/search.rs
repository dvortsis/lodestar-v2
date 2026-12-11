//! Search: the live indexer, started with the server.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Danger, Field, Preview, Section};
use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Search {
    /// Keep the torrent index up to date (§8).
    pub enabled: bool,
    /// The index writer's heap, in MiB.
    pub heap_mib: u32,
    /// Build the trigram index that `/…/` searches use (§8, RX-1). Off
    /// is the low-resource mode: regex searches are refused. Turned back
    /// on, it is backfilled in the background, and regex searches are
    /// slower until that finishes.
    pub trigram: bool,
}

impl Default for Search {
    fn default() -> Self {
        Search::from_config(&Config::default())
    }
}

impl Section for Search {
    const SECTION: &'static str = "search";
    const FIELDS: &'static [Field] = &[
        Field::new("enabled")
            .file("search.enabled")
            .restart()
            .group("search")
            .preview()
            .danger(Danger::Disruptive),
        Field::new("heap_mib")
            .file("search.heap_mib")
            .restart()
            .range(16, 8192)
            .group("index")
            .advanced()
            .unit("mebibytes")
            .preview(),
        // Restart-only: the index is opened to its generations once
        // (`ServingConfig::trigram`).
        Field::new("trigram")
            .file("search.trigram")
            .restart()
            .group("index")
            .advanced()
            .preview()
            .keywords(),
    ];

    fn from_config(config: &Config) -> Self {
        Search {
            enabled: config.search.enabled,
            heap_mib: u32::try_from(config.search.heap_mib).unwrap_or(u32::MAX),
            trigram: config.search.trigram,
        }
    }

    fn preview(&self, field: &str) -> Preview {
        match field {
            "enabled" if !self.enabled => Preview::default().warn(
                "search_stops",
                "Search stops after the restart, until you turn it back on.",
            ),
            "heap_mib" => Preview::default().estimate("memory_mib", self.heap_mib),
            "trigram" if !self.trigram => Preview::default().warn(
                "regex_refused",
                "After the restart, searches with a /…/ pattern are refused, and alerts that \
                 use one wait, until you turn this back on. Disk is saved on torrents indexed \
                 from then on; the space already used comes back only after lodestar reindex \
                 (server stopped).",
            ),
            "trigram" => Preview::default().warn(
                "trigram_backfill",
                "If it was off, after the restart the index adds it to every torrent it holds; \
                 until that finishes, /…/ searches check every name and may stop at their \
                 time limit.",
            ),
            _ => Preview::default(),
        }
    }

    fn apply(&self, field: &str, config: &mut Config) {
        match field {
            "enabled" => config.search.enabled = self.enabled,
            "heap_mib" => config.search.heap_mib = self.heap_mib as usize,
            "trigram" => config.search.trigram = self.trigram,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trigram_index_is_on_by_default_and_applies_to_the_config() {
        assert!(Search::default().trigram);
        let mut config = Config::default();
        let off = Search {
            trigram: false,
            ..Search::default()
        };
        off.apply("trigram", &mut config);
        assert!(!config.search.trigram);
        assert!(!Search::from_config(&config).trigram);
        // Each value has its own warning: off refuses regex, on re-reads
        // every torrent.
        let codes = |s: &Search| -> Vec<String> {
            s.preview("trigram")
                .warnings
                .into_iter()
                .map(|w| w.code)
                .collect()
        };
        assert_eq!(codes(&off), ["regex_refused"]);
        assert_eq!(codes(&Search::default()), ["trigram_backfill"]);
    }
}
