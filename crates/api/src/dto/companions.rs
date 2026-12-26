//! `/companions` (architecture §18.10, §12; plan
//! `docs/plan/2026-11-06-v06-companions.md` CMP-6): the companions Lodestar
//! can install, detect and supervise, what an install or removal would do,
//! their templates and the password-gated credential reveal (Q5).
//!
//! **What never appears here:** a credential outside [`RevealedCredential`]
//! (the reveal's own response), a path on this machine (a removal names
//! the companion's folder relative to the data folder), a download URL or
//! a peer address. Template responses carry back only what you typed into
//! the request, built into the template.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::REDACTED;
use super::ops::EgressSetting;

/// The last health check the manager saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CompanionHealth {
    Unknown,
    Healthy,
    Unhealthy,
}

/// How much of the sandbox holds for a companion Lodestar runs on this
/// computer (owner cq3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLevel {
    /// Lodestar's data is out of its reach.
    Full,
    /// Its files are kept apart from Lodestar's, but something less is not
    /// covered (`reason` says what).
    Partial,
    /// No sandbox: it runs under Lodestar's own account and could read
    /// Lodestar's data.
    None,
}

/// Why the sandbox holds as it does, as a stable code from a closed set:
/// `landlock` (full: Landlock with Unix-socket mediation);
/// `landlock_unix_sockets` (partial: files are confined, Unix sockets
/// reached by path are not); `landlock_no_scopes` (partial: also no signal
/// or abstract-socket scoping); `landlock_old_abi` (partial: also no
/// truncation control); `landlock_unavailable` (none: the kernel has no
/// Landlock, or it's off); `no_safe_wrapper` (none: Windows, where no safe
/// sandbox wrapper exists); `unsupported_platform` (none); `unknown` (a
/// reason this version doesn't name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxReason {
    /// `full`: Landlock, with Unix-socket mediation.
    Landlock,
    /// `partial`: Landlock confines files, but not Unix sockets reached by
    /// path.
    LandlockUnixSockets,
    /// `partial`: also no signal or abstract-socket scoping.
    LandlockNoScopes,
    /// `partial`: also no truncation control.
    LandlockOldAbi,
    /// `none`: the kernel has no Landlock, or it's off.
    LandlockUnavailable,
    /// `none`: Windows, where no safe sandbox wrapper exists.
    NoSafeWrapper,
    /// `none`: a platform with no sandbox support.
    UnsupportedPlatform,
    /// A reason this version doesn't name.
    Unknown,
}

/// The sandbox a companion runs in, or would run in, on this computer.
/// Anything but `full` is shown as a warning in the install confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionSandbox {
    #[schema(inline)]
    pub level: SandboxLevel,
    #[schema(inline)]
    pub reason: SandboxReason,
}

/// A template a companion offers (CMP-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKind {
    /// A `docker compose` service.
    Compose,
    /// A filled Unraid Community Applications template.
    Unraid,
}

/// The login setting Lodestar replaced in a companion it installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginWas {
    /// No login.
    None,
    /// Left to another program.
    External,
    /// Not asked of local addresses.
    Local,
}

/// Whom a companion's web login is asked of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginAsk {
    /// Everyone, on this computer too.
    Always,
    /// Not of local addresses.
    NotLocal,
}

/// The web login of a companion Lodestar installed and looks after
/// (Prowlarr).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionLogin {
    /// Whom it's asked of, as you chose: `always` unless you changed it.
    #[schema(inline)]
    pub ask: LoginAsk,
    /// The setting Lodestar replaced so that everyone is asked, until
    /// you've shown the password or, for a login of your own, for 30 days;
    /// null when it replaced none, or when `ask` isn't `always`.
    #[schema(required = true, inline)]
    pub changed: Option<LoginWas>,
    /// The user name of the login Lodestar made; its password is the
    /// credential `webui_password`. Null when you made the login yourself.
    #[schema(required = true)]
    pub user: Option<String>,
}

/// Why the last start of a companion Lodestar installed failed, where
/// there's something you can do about it. It's stopped. One whose first
/// start failed (`start_…`) isn't installed: the install was undone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionFailure {
    /// `host_settings_refused` (it refused its own settings),
    /// `login_not_asked` (its web page opened without a login),
    /// `login_not_saved` (Lodestar couldn't save something about its
    /// login, as on a full disk),
    /// `not_confirmed` (Lodestar couldn't check or set its settings in
    /// time, or something else answered on its port),
    /// `downloads_home` (its downloads folder is a home folder, holds one or
    /// is hidden in one),
    /// `api_key_missing` (Lodestar has no key for it: make a new one),
    /// `settings_damaged` (its settings file can't be read),
    /// `start_not_made` (no process could be started for it),
    /// `start_port_taken` (another program holds its port),
    /// `start_ended` (it started and ended by itself) or
    /// `start_no_answer` (it started and didn't answer on its port).
    pub code: String,
    /// The settings file that holds `setting`, or that's damaged, on this
    /// computer; null when neither is so.
    #[schema(required = true)]
    pub file: Option<String>,
    /// The element to delete from `file`, which puts that setting back to
    /// its default: a name, never its value. Null when the companion named
    /// none that can be fixed there.
    #[schema(required = true)]
    pub setting: Option<String>,
}

/// One companion: the list's row and the detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Companion {
    /// Where you added it, and whether it answers there. Null when you
    /// didn't add it, or Lodestar installed it.
    #[schema(required = true)]
    pub added: Option<CompanionAdded>,
    /// The version an install or update would fetch here; null when it's
    /// up to date or can't be installed here (`refusal` says why).
    #[schema(required = true)]
    pub available: Option<String>,
    /// The stored credentials, by field (`webui_password`, `api_key`):
    /// names only, never values. What `…/reveal` can show. Also the one
    /// Lodestar signs in with, for a companion it installed, when it's gone:
    /// `…/regenerate` makes a new one.
    pub credentials: Vec<String>,
    /// Its route (Q18), read from its saved row as its start reads it.
    /// Null unless `runs` is `lodestar` (elsewhere whatever runs it sets
    /// its route), and for a companion that takes no route (gluetun).
    /// Read-only here: `PUT /companions/{id}/egress` changes it.
    #[schema(required = true)]
    pub egress: Option<CompanionEgress>,
    /// Why its last start failed, where the row can say what to do. Null
    /// otherwise.
    #[schema(required = true)]
    pub failure: Option<CompanionFailure>,
    /// Null when Lodestar didn't install it.
    #[schema(required = true, inline)]
    pub health: Option<CompanionHealth>,
    /// The catalogue id, e.g. `qbittorrent`.
    pub id: String,
    /// Whether its traffic follows the crawl interface (owner §1.7.2,
    /// X-vpn-companions). Null when no crawl interface is set, or when it
    /// isn't there or takes no route.
    #[schema(required = true, inline)]
    pub interface: Option<CompanionInterface>,
    /// The version Lodestar installed; null when it didn't.
    #[schema(required = true)]
    pub installed: Option<String>,
    /// The SPDX licence id, e.g. `GPL-2.0-or-later`.
    pub licence: String,
    /// Its web login. Null for a companion with none of its own, one
    /// Lodestar didn't install, and before its first start.
    #[schema(required = true)]
    pub login: Option<CompanionLogin>,
    /// Its display name, e.g. `qBittorrent`.
    pub name: String,
    /// Off and never installed unless you switch it on (FlareSolverr).
    pub opt_in: bool,
    /// Why it can't be installed or updated here, as a stable code
    /// (`native_in_container`, `awaiting_pin`, `unsupported_platform`,
    /// `guided_only`, …); null when it can, or when it's up to date.
    #[schema(required = true)]
    pub refusal: Option<String>,
    /// Where it runs, or would run if it were installed here.
    #[schema(inline)]
    pub runs: CompanionRuns,
    /// The sandbox it runs in, or would run in, on this computer. Null
    /// unless `runs` is `lodestar`.
    #[schema(required = true)]
    pub sandbox: Option<CompanionSandbox>,
    /// The sandbox level its install was confirmed at, or the lower one
    /// you last accepted (X-companion-sandbox-start). Null when Lodestar
    /// didn't install it, before its first start records one, or when
    /// that record can't be read.
    #[schema(required = true, inline)]
    pub sandbox_confirmed: Option<SandboxLevel>,
    /// The user name of the web login Lodestar made for it, to open its web
    /// page with; its password is the credential `webui_password`. Null
    /// where Lodestar made none.
    #[schema(required = true)]
    pub sign_in_as: Option<String>,
    /// Why Lodestar holds it stopped, as a stable code; null when it
    /// doesn't. `sandbox_level_dropped`: the sandbox on this computer is
    /// below `sandbox_confirmed` (or that record can't be read), so it
    /// isn't started until you accept `sandbox`'s level with
    /// `POST /companions/{id}/restart`.
    #[schema(required = true)]
    pub held: Option<String>,
    /// The templates it offers.
    #[schema(inline)]
    pub templates: Vec<TemplateKind>,
}

/// A companion you run and added by its address or after a detection.
/// Lodestar asks it for its version every 30 seconds, without signing in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionAdded {
    /// Where Lodestar reaches it, e.g. `http://192.168.1.5:8080`.
    pub address: String,
    /// You confirmed Lodestar's settings for it. Without that, no source
    /// or download client counts on it.
    pub confirmed: bool,
    /// What the last checks saw. It's only what whoever answers there says:
    /// it confirms nothing, and nothing is set by it. Null until the first
    /// check at this address has run.
    #[schema(required = true, inline)]
    pub seen: Option<CompanionSeen>,
}

/// What Lodestar's checks saw at the address of a companion you added. Any
/// program can answer as another does, so none of these says that it's the
/// companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompanionSeen {
    /// Something answers as that program would.
    Answers,
    /// Something answers, but not as that program would.
    AnswersOtherwise,
    /// Lodestar can't reach it there: nothing answers, the name doesn't
    /// resolve, or its certificate or address is refused.
    NoAnswer,
}

/// Whether a companion's traffic follows the crawl interface, when one
/// is set (X-vpn-companions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompanionInterface {
    /// Lodestar runs it on its direct route, and binds it to the
    /// interface: it's held while the interface is down.
    Follows,
    /// Lodestar runs it on its direct route, but it can't be bound to an
    /// interface, so it isn't started. A SOCKS5 route lets Prowlarr run;
    /// FlareSolverr takes none.
    CantFollow,
    /// Lodestar doesn't run it, so its traffic goes wherever whatever runs
    /// it sends it. Lodestar never changes its network setting.
    NotRunByLodestar,
}

/// Where a companion runs (CMP-9a's "where it runs").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompanionRuns {
    /// On this computer, started and stopped by Lodestar: where Lodestar
    /// installed it, or where an install here would put it.
    Lodestar,
    /// In a container of its own, set up from its compose service or
    /// Unraid template: Lodestar runs in a container, so it doesn't
    /// install, start or stop companions.
    OwnContainer,
    /// Wherever you run it: you added it yourself, Lodestar found it
    /// running, or its own installer is offered for you to run
    /// (`guided_only`). Lodestar only connects to it, and doesn't start or
    /// stop it.
    Yours,
    /// Nowhere yet: Lodestar can't install it here (`refusal` says why),
    /// and nobody added it.
    NotHere,
}

/// Where a companion's route comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EgressFrom {
    /// Its own saved route, used at every start.
    Saved,
    /// Nothing is saved for it yet, so this is the route of the source it
    /// serves, which it copies as its own at its next start (Q18). A later
    /// change to that source's route doesn't reach it once it's copied.
    Source,
}

/// A companion's route (Q18): the same setting, with the same names, as a
/// source's route. A SOCKS5 route carries no credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionEgress {
    #[schema(inline)]
    pub from: EgressFrom,
    /// The route. Null when the saved setting can't be read: the
    /// companion's route then stays down, never direct, until it's set
    /// again.
    #[schema(required = true)]
    pub setting: Option<EgressSetting>,
}

/// `PUT /companions/{id}/egress`: the new route, and the admin password
/// entered again (a route change always needs it, as a source's does).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompanionEgressRequest {
    pub egress: EgressSetting,
    #[serde(default)]
    pub password: Option<String>,
}

impl fmt::Debug for CompanionEgressRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompanionEgressRequest")
            .field("egress", &self.egress)
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// `PUT /companions/{id}/login`: whom to ask for its web login. `password`,
/// the admin password entered again, is needed for `not_local`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompanionLoginRequest {
    #[schema(inline)]
    pub ask: LoginAsk,
    #[serde(default)]
    pub password: Option<String>,
}

impl fmt::Debug for CompanionLoginRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompanionLoginRequest")
            .field("ask", &self.ask)
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// The choice was saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionLoginChanged {
    /// The companion does so now. False: it isn't running or didn't confirm
    /// it, and it does from its next start.
    pub applied: bool,
    #[schema(inline)]
    pub ask: LoginAsk,
    pub id: String,
}

/// The route was saved. `restarting` says whether the companion's restart
/// on it has begun; when it hasn't, the route is saved but not applied yet,
/// and it's used at the companion's next start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionEgressChanged {
    /// The route as saved now.
    pub egress: CompanionEgress,
    pub id: String,
    /// Why it isn't restarting on the new route, as a stable code
    /// (`not_wired`, `busy`, `restart_failed`, `sandbox_level_dropped`, …); null
    /// when it is.
    #[schema(required = true)]
    pub not_restarted: Option<String>,
    /// True once its restart on the new route has begun. That isn't yet
    /// running on it: the companion's row (its `health`) shows when it's
    /// back, as after `POST …/restart`. False: saved, not applied yet.
    pub restarting: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionList {
    pub companions: Vec<Companion>,
}

/// What an install or update would fetch, shown before you confirm it.
/// The confirmation echoes `version` and `sha256` exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InstallOffer {
    /// The disk is read-only for Lodestar, as its Linux service is set up:
    /// it can save downloads only in a folder the system opened to it. A
    /// folder that passes the install's own check is still taken.
    pub disk_read_only: bool,
    pub id: String,
    /// The SPDX licence id.
    pub licence: String,
    pub name: String,
    /// The installed version this update replaces; null for an install.
    #[schema(required = true)]
    pub replaces: Option<String>,
    /// The sandbox it would run in on this computer. With level `none`,
    /// the install needs `accept_unsandboxed`.
    pub sandbox: CompanionSandbox,
    /// The pinned SHA-256 of the download, 64 lowercase hex digits.
    pub sha256: String,
    pub size_bytes: u64,
    pub version: String,
}

/// `POST /companions/{id}/install`: the offer's version and SHA-256,
/// echoed. Anything else is `409 confirmation_mismatch`. When the offer's
/// sandbox level is `none`, `accept_unsandboxed` must be true, or it's
/// `409 unsandboxed_unconfirmed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompanionInstallRequest {
    /// Where a native qBittorrent saves what it downloads: an existing
    /// folder outside Lodestar's data folder, an absolute path on this
    /// computer (X-crfix-companions CMP-02). Required for its first
    /// install (`downloads_required`); an update keeps the saved one unless
    /// another is given. A companion that downloads nothing refuses it
    /// (`takes_no_downloads`).
    #[serde(default)]
    pub downloads: Option<String>,
    /// You accept that the companion runs without a sandbox and could read
    /// Lodestar's data. Needed only when the offer's sandbox level is
    /// `none`; false when left out.
    #[serde(default)]
    pub accept_unsandboxed: bool,
    pub sha256: String,
    pub version: String,
}

/// `POST /companions/{id}/restart`: the body may be left out. To start a
/// companion held at `sandbox_level_dropped`, set `accept_unsandboxed`
/// and name the level you were shown (the row's `sandbox.level`): it's
/// recorded as confirmed, then the companion restarts. Refused
/// `409 sandbox_level_dropped` unless `level` is the level this computer
/// gives now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompanionRestartRequest {
    /// You accept that it runs at `level`, below the level its install
    /// was confirmed at. False when left out; true needs `level`.
    #[serde(default)]
    pub accept_unsandboxed: bool,
    /// The level you were shown and accept. Only with
    /// `accept_unsandboxed`.
    #[serde(default)]
    #[schema(inline)]
    pub level: Option<SandboxLevel>,
}

/// What a removal deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemovalItemKind {
    /// A folder, relative to the data folder, with everything in it.
    Folder,
    /// A credential's `settings` row, if it's there.
    Setting,
    /// Not deleted: the companion's downloads folder, outside its own
    /// folder (X-crfix-companions CMP-02), named as a full path so you
    /// know it stays.
    Kept,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RemovalItem {
    #[schema(inline)]
    pub kind: RemovalItemKind,
    /// `companions/<id>` for the folder; the row key for a setting; the
    /// full path for a kept folder.
    pub name: String,
}

/// Exactly what removing a companion deletes: shown first, and returned
/// again once it's done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RemovalPlan {
    pub deletes: Vec<RemovalItem>,
    pub id: String,
    /// Whether it has been removed (`POST`), or is only shown (`GET`).
    pub removed: bool,
}

/// `POST /companions/{id}/remove`: `confirm` is the companion's id, typed
/// or echoed. Anything else is `409 confirmation_mismatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveRequest {
    pub confirm: String,
}

/// A companion's recent output, redacted again on the way out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionLogs {
    pub id: String,
    /// Oldest first.
    pub lines: Vec<String>,
}

/// How a templated companion's traffic leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateRoute {
    /// Straight out, on Lodestar's network.
    #[default]
    Direct,
    /// Through a gluetun generated with it.
    Gluetun,
    /// Through the gluetun container you already run
    /// (`gluetun_container`).
    ExistingGluetun,
}

fn default_network() -> String {
    "lodestar".into()
}

fn default_id() -> String {
    "1000".into()
}

/// `POST /companions/{id}/template`: what the template is built from,
/// each value checked as `lodestar companion compose` checks it. Of a
/// template that's built, its settings and downloads folders are kept, so
/// no other companion's template is given them (CMP-03); nothing else is
/// stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateRequest {
    /// Lodestar's companion-files folder on the host, for an Unraid
    /// template with gluetun: the template mounts gluetun's post-rules file
    /// from it. In a container it's the host folder mounted at
    /// `/companions`, where Lodestar saves the file as root at start-up;
    /// the template uses it only if that file is exact and root's.
    /// Natively it's a folder you name, outside the data folder, where
    /// Lodestar saves the file; there is no default. Unset, or when the
    /// file can't be used, you save the file yourself.
    #[serde(default)]
    pub companions_dir: Option<String>,
    /// The host folder for its settings.
    #[serde(default)]
    pub config_dir: Option<String>,
    /// Lodestar's own data folder on the host: the folder mapped to
    /// `/data` (Unraid's Data path, `/mnt/cache/appdata/lodestar` by
    /// default). No template folder may overlap it. Required when
    /// Lodestar runs in a container, which can't see it
    /// (`data_dir_required`, CMP-03); natively Lodestar knows its own and
    /// checks this one too.
    #[serde(default)]
    pub data_dir: Option<String>,
    /// The host folder it saves downloads in.
    #[serde(default)]
    pub downloads: Option<String>,
    /// The gluetun container's name, with `route: existing_gluetun`.
    #[serde(default)]
    pub gluetun_container: Option<String>,
    #[schema(inline)]
    pub kind: TemplateKind,
    /// The Docker network Lodestar is on; `lodestar` by default.
    #[serde(default = "default_network")]
    pub network: String,
    /// `1000` by default.
    #[serde(default = "default_id")]
    pub pgid: String,
    /// `1000` by default.
    #[serde(default = "default_id")]
    pub puid: String,
    #[serde(default)]
    #[schema(inline)]
    pub route: TemplateRoute,
}

/// One filled Unraid template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnraidFile {
    /// The path on your Unraid server's web UI that opens the saved
    /// template in Add Container.
    pub add_container_path: String,
    /// Label and value, in the form's order, for filling it by hand.
    pub fields: Vec<UnraidField>,
    /// `my-<name>.xml`.
    pub file_name: String,
    pub xml: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnraidField {
    pub label: String,
    /// Empty for a VPN setting you fill in yourself.
    pub value: String,
}

/// A generated template, to copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionTemplate {
    /// The compose document, for `kind: compose`; null otherwise.
    #[schema(required = true)]
    pub compose: Option<String>,
    pub id: String,
    #[schema(inline)]
    pub kind: TemplateKind,
    /// gluetun's template first when it's generated, then the
    /// companion's, for `kind: unraid`; empty otherwise.
    pub unraid: Vec<UnraidFile>,
}

/// `POST …/reveal`: the admin password, entered again (Q5). Asked every
/// time, never remembered.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevealRequest {
    #[serde(default)]
    pub password: Option<String>,
}

impl fmt::Debug for RevealRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevealRequest")
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// One stored credential, in the clear: the reveal's response alone
/// carries it, with `Cache-Control: no-store`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevealedCredential {
    /// `webui_password` or `api_key`.
    pub field: String,
    pub id: String,
    pub value: String,
}

impl fmt::Debug for RevealedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevealedCredential")
            .field("field", &self.field)
            .field("id", &self.id)
            .field("value", &REDACTED)
            .finish()
    }
}

/// `202` for a restart or a regenerated credential: the change is under
/// way; the companion's row says when it's done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionAccepted {
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_reach_debug() {
        let r = RevealRequest {
            password: Some("hunter22hunter".into()),
        };
        assert!(!format!("{r:?}").contains("hunter"));
        let c = RevealedCredential {
            field: "api_key".into(),
            id: "prowlarr".into(),
            value: "0123456789abcdef0123456789abcdef".into(),
        };
        assert!(!format!("{c:?}").contains("0123456789"));
    }

    #[test]
    fn template_defaults_match_the_cli() {
        let t: TemplateRequest = serde_json::from_str(r#"{"kind":"compose"}"#).unwrap();
        assert_eq!(
            (t.network.as_str(), t.puid.as_str(), t.pgid.as_str()),
            ("lodestar", "1000", "1000")
        );
        assert_eq!(t.route, TemplateRoute::Direct);
        assert!(serde_json::from_str::<TemplateRequest>(r#"{"kind":"compose","x":1}"#).is_err());
    }
}
