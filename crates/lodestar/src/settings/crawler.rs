//! Crawler: the pause and the intensity (both live) and the metadata
//! fetch limits.
//!
//! A new intensity reaches the running DHT node at once (its query and
//! reply rates and its cap on outstanding queries). The fetch pool's
//! socket count, which follows the intensity when `max_sockets` is 0
//! (or unset in `config.toml`), takes it at the next start.
//!
//! `paused` is the crawler's pause (`POST /crawler/pause`, B14): saved
//! here so it survives a restart, applied to the running pipeline by
//! [`follow_control`], and never set in `config.toml` or the
//! environment.
//!
//! `interface` (X-vpn-bind-ui) limits the crawl to one network interface
//! (`dht.interface`), at the next start. Empty is any route. Its saved
//! value is fail-closed ([`Field::fail_closed`]): one that turns invalid
//! fails the start instead of being skipped.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_dht::node::NodeHandle;
use lodestar_pipeline::Control;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use utoipa::ToSchema;

use super::{Auto, Field, Preview, Section};
use crate::config::{
    BIND_WITH_INTERFACE, Config, EncryptionName, IntensityName, InterfaceRefusal,
    bind_allows_interface, crawl_interface_name,
};

/// Why a VPN interface can't be saved on Windows (X-vpn-bind-win).
pub const WINDOWS_INTERFACE: &str = "Not available on Windows yet: Lodestar can't yet stop \
     crawl traffic from leaving by another network adapter there. Leave it empty.";

/// How hard the DHT crawler works (architecture §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Intensity {
    Low,
    Balanced,
    Aggressive,
}

impl Intensity {
    pub const fn name(self) -> &'static str {
        match self {
            Intensity::Low => "low",
            Intensity::Balanced => "balanced",
            Intensity::Aggressive => "aggressive",
        }
    }
}

/// Message stream encryption for metadata fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Encryption {
    Prefer,
    Require,
    Disable,
}

/// The intensity applies at once to the DHT; the fetch pool follows at
/// the next start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Crawler {
    // Undocumented here: a field's own description would wrap the
    // inlined enum in a `oneOf`.
    #[schema(inline)]
    pub intensity: Intensity,
    #[schema(inline)]
    pub encryption: Encryption,
    /// Concurrent metadata fetches; 0 follows the intensity (100, 400,
    /// 1000). Not null: in a patch, null resets a field.
    pub max_sockets: u32,
    /// Seconds before a metadata fetch gives up.
    pub timeout_secs: u64,
    /// The largest info dict fetched, in MiB.
    pub max_metadata_mib: u64,
    /// Harvesting and metadata fetching are paused; the DHT node still
    /// answers other nodes.
    pub paused: bool,
    /// The network interface the crawl is limited to (`wg0`, `tun0`), at
    /// the next start; empty for any route. Not null: in a patch, null
    /// resets a field.
    pub interface: String,
}

impl Default for Crawler {
    fn default() -> Self {
        Crawler::from_config(&Config::default())
    }
}

impl Section for Crawler {
    const SECTION: &'static str = "crawler";
    const FIELDS: &'static [Field] = &[
        Field::new("intensity")
            .file("dht.intensity")
            .env("LODESTAR_INTENSITY")
            .group("intensity")
            .widget("radio")
            .preview()
            .keywords(),
        Field::new("encryption")
            .file("fetch.encryption")
            .restart()
            .group("fetching")
            .widget("radio"),
        Field::new("max_sockets")
            .file("fetch.max_sockets")
            .restart()
            .range(0, 4096)
            .group("fetching")
            .advanced()
            .unit("connections")
            .auto(Auto::Int(0))
            .preview(),
        Field::new("timeout_secs")
            .file("fetch.timeout_secs")
            .restart()
            .range(1, 120)
            .group("fetching")
            .advanced()
            .unit("seconds"),
        Field::new("max_metadata_mib")
            .file("fetch.max_metadata_mib")
            .restart()
            .range(1, 64)
            .group("fetching")
            .advanced()
            .unit("mebibytes"),
        Field::new("paused").group("intensity"),
        Field::new("interface")
            .file("dht.interface")
            .restart()
            .group("vpn")
            .keywords()
            // `/` is never an interface name (Linux's rule), and Windows
            // refuses any name: a saved value of the wrong type fails the
            // start as an invalid name.
            .fail_closed("/"),
    ];

    fn from_config(config: &Config) -> Self {
        Crawler {
            intensity: match config.dht.intensity {
                IntensityName::Low => Intensity::Low,
                IntensityName::Balanced => Intensity::Balanced,
                IntensityName::Aggressive => Intensity::Aggressive,
            },
            encryption: match config.fetch.encryption {
                EncryptionName::Prefer => Encryption::Prefer,
                EncryptionName::Require => Encryption::Require,
                EncryptionName::Disable => Encryption::Disable,
            },
            max_sockets: config
                .fetch
                .max_sockets
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
            timeout_secs: config.fetch.timeout_secs,
            max_metadata_mib: config.fetch.max_metadata_mib as u64,
            // Only ever saved in the app.
            paused: false,
            interface: config.dht.interface.clone().unwrap_or_default(),
        }
    }

    fn preview(&self, field: &str) -> Preview {
        match field {
            // The fetch pool's size these values give, at the next start.
            "intensity" | "max_sockets" => {
                Preview::default().estimate("sockets", self.fetch_sockets())
            }
            _ => Preview::default(),
        }
    }

    fn check(&self, field: &str) -> Result<(), String> {
        match field {
            "interface" => check_interface(&self.interface, cfg!(windows)),
            _ => Ok(()),
        }
    }

    fn check_config(&self, field: &str, config: &Config) -> Result<(), String> {
        if field == "interface"
            && !self.interface.is_empty()
            && !bind_allows_interface(&config.dht.bind)
        {
            return Err(format!("In config.toml, {BIND_WITH_INTERFACE}."));
        }
        Ok(())
    }

    fn apply(&self, field: &str, config: &mut Config) {
        match field {
            "intensity" => config.dht.intensity = self.intensity.into(),
            "encryption" => {
                config.fetch.encryption = match self.encryption {
                    Encryption::Prefer => EncryptionName::Prefer,
                    Encryption::Require => EncryptionName::Require,
                    Encryption::Disable => EncryptionName::Disable,
                }
            }
            "max_sockets" => {
                config.fetch.max_sockets =
                    (self.max_sockets > 0).then_some(self.max_sockets as usize)
            }
            "timeout_secs" => config.fetch.timeout_secs = self.timeout_secs,
            "max_metadata_mib" => config.fetch.max_metadata_mib = self.max_metadata_mib as usize,
            // The services read it from the registry, not the config.
            "paused" => {}
            // Empty is any route, as unset is.
            "interface" => {
                config.dht.interface = (!self.interface.is_empty()).then(|| self.interface.clone())
            }
            _ => {}
        }
    }
}

/// `crawler.interface` as it's checked on Windows (`windows`) or
/// elsewhere: `config.toml`'s own rule ([`crawl_interface_name`]), so the
/// two never disagree, with messages for the form.
pub fn check_interface(name: &str, windows: bool) -> Result<(), String> {
    match crawl_interface_name(Some(name), windows) {
        Ok(_) => Ok(()),
        Err(InterfaceRefusal::Windows) => Err(WINDOWS_INTERFACE.into()),
        // Only off Windows (Windows refuses first): Linux's rule.
        Err(InterfaceRefusal::Invalid(_)) => {
            Err("Not a valid interface name: 1 to 15 characters, with no spaces, / or :.".into())
        }
    }
}

impl Crawler {
    /// Concurrent metadata fetches: `max_sockets`, or the intensity's
    /// when it's 0, as `Config::pipeline_config` sizes the fetch pool
    /// (a test holds them together).
    pub fn fetch_sockets(&self) -> u32 {
        if self.max_sockets > 0 {
            return self.max_sockets;
        }
        match self.intensity {
            Intensity::Low => 100,
            Intensity::Balanced => 400,
            Intensity::Aggressive => 1000,
        }
    }
}

impl From<Intensity> for IntensityName {
    fn from(i: Intensity) -> IntensityName {
        match i {
            Intensity::Low => IntensityName::Low,
            Intensity::Balanced => IntensityName::Balanced,
            Intensity::Aggressive => IntensityName::Aggressive,
        }
    }
}

impl From<Intensity> for lodestar_dht::node::Intensity {
    fn from(i: Intensity) -> lodestar_dht::node::Intensity {
        IntensityName::from(i).into()
    }
}

/// How long to wait for the DHT node to start before trying again.
const NODE_RETRY: Duration = Duration::from_millis(500);

/// Hands every new intensity to the DHT node behind `node` (set once it
/// has started). Runs until the registry is dropped.
pub fn follow_intensity(
    mut rx: watch::Receiver<Crawler>,
    node: Arc<Mutex<Option<NodeHandle>>>,
) -> JoinHandle<()> {
    // The node starts with the value the receiver has now; read it
    // before the task first runs, so a change in between isn't missed.
    let mut applied = rx.borrow_and_update().intensity;
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            loop {
                let want = rx.borrow_and_update().intensity;
                if want == applied {
                    break;
                }
                let handle = node.lock().expect("dht handle lock").clone();
                match handle {
                    Some(h) if h.set_intensity(want.into()).await => {
                        lodestar_log::log_event!(
                            crate::logging::events::SETTINGS_INTENSITY,
                            intensity = want.name()
                        );
                        applied = want;
                    }
                    // Not started yet, or restarting.
                    _ => tokio::time::sleep(NODE_RETRY).await,
                }
            }
        }
    })
}

/// Hands every change of the pause to the running pipeline and records
/// pause, resume and intensity changes as events, however they were made
/// (`/crawler` or `PATCH /settings/crawler`). Each is applied and
/// recorded once: [`Control`] ignores a repeat. Runs until the registry
/// is dropped.
pub fn follow_control(mut rx: watch::Receiver<Crawler>, control: Control) -> JoinHandle<()> {
    rx.borrow_and_update();
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            // The value as it is when the control's lock is taken, not
            // when the change was seen (see `Control::sync`).
            control
                .sync(|| {
                    let now = rx.borrow_and_update();
                    (now.paused, now.intensity.into())
                })
                .await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_previewed_socket_count_is_the_fetch_pools() {
        for intensity in [Intensity::Low, Intensity::Balanced, Intensity::Aggressive] {
            for max_sockets in [0, 1, 250] {
                let c = Crawler {
                    intensity,
                    max_sockets,
                    ..Crawler::default()
                };
                let mut config = Config::default();
                c.apply("intensity", &mut config);
                c.apply("max_sockets", &mut config);
                let pool = config.pipeline_config().unwrap().pool.max_sockets;
                assert_eq!(c.fetch_sockets() as usize, pool, "{c:?}");
            }
        }
    }
}
