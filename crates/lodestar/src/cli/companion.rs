//! `lodestar companion list|install|remove|compose` (architecture §11;
//! plan 2026-11-06-v06-companions §4.3 CMP-5).
//!
//! - `list`: each catalogue companion, what's installed, and whether this
//!   machine can install it natively (or why not).
//! - `install <id>`: shows the pinned version and its SHA-256; installs
//!   only with `--sha256` naming exactly that hash. There's no `--yes`.
//! - `remove <id>`: shows exactly what it deletes; deletes with `--yes`.
//! - `compose <id>`: prints CMP-7's compose service.
//! - `accept-sandbox <id>`: for a companion held because the sandbox here
//!   is below the level its install was confirmed at, shows both levels;
//!   with `--accept-unsandboxed`, records this computer's level so it
//!   starts with the server (X-companion-sandbox-start).
//!
//! `install` and `remove` change the store's credential rows, so they run
//! with the server stopped, like `vacuum`; `accept-sandbox` takes the same
//! companion lock, so it does too.

use std::sync::{Arc, Mutex};

use clap::{Args, Subcommand};
use lodestar_companions::catalogue::Sha256;
use lodestar_companions::compose::{self, DataFolder, DataFolders, Paths, Route, ServiceInput};
use lodestar_companions::inputs::{ContainerName, HostPath, NetworkName, Pgid, Puid};
use lodestar_companions::manager::{
    InstallToken, Manager, ManagerError, Offer, Refusal, SandboxStatus,
};
use lodestar_companions::supervise::limits::{Level, Sandboxed};
use lodestar_companions::{Catalogue, CompanionId};
use lodestar_store::Store;

use super::lock::StoreLock;
use super::util::{Failure, Outcome, failed, refuse_during_update_rollback};
use crate::config::Config;

#[derive(Debug, Args, PartialEq, Eq)]
pub struct CompanionArgs {
    #[command(subcommand)]
    pub command: CompanionCommand,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum CompanionCommand {
    /// Show each companion, what's installed and whether it can be
    /// installed here
    List,
    /// Install or update a companion (server stopped): without --sha256
    /// it shows what it would install
    Install {
        /// The companion's id, like qbittorrent
        id: String,
        /// The SHA-256 `install` showed, typed or pasted, to confirm
        #[arg(long, value_name = "HEX")]
        sha256: Option<String>,
        /// qBittorrent's downloads folder: an existing folder outside
        /// Lodestar's data folder, which removing qBittorrent keeps.
        /// Needed on a first install; an update keeps the saved one
        #[arg(long, value_name = "FOLDER")]
        downloads: Option<String>,
        /// Accept that it runs without a sandbox, under Lodestar's own
        /// account, where it could read Lodestar's data. Needed only where
        /// `install` shows the sandbox is off
        #[arg(long)]
        accept_unsandboxed: bool,
    },
    /// Remove an installed companion and its credentials (server
    /// stopped): without --yes it shows what it would delete
    Remove {
        id: String,
        #[arg(long)]
        yes: bool,
    },
    /// Print a compose service for running the companion in Docker
    Compose(ComposeArgs),
    /// Accept a lower sandbox level for a companion that wasn't started
    /// because of it (server stopped): without --accept-unsandboxed it
    /// shows the level it was installed with and the level here
    AcceptSandbox {
        /// The companion's id, like qbittorrent
        id: String,
        /// Accept that it runs at this computer's lower sandbox level,
        /// where it could reach more of Lodestar's data
        #[arg(long)]
        accept_unsandboxed: bool,
    },
}

#[derive(Debug, Args, PartialEq, Eq)]
pub struct ComposeArgs {
    pub id: String,
    /// The host folder for its settings
    #[arg(long, value_name = "PATH")]
    pub config_dir: Option<String>,
    /// The host folder it saves downloads in
    #[arg(long, value_name = "PATH")]
    pub downloads: Option<String>,
    /// Lodestar's own data folder on the host, which no companion folder
    /// may overlap: the folder mapped to /data (on Unraid, the Data path,
    /// /mnt/cache/appdata/lodestar by default). Required when Lodestar
    /// runs in a container, or when this account can't see the folder (the
    /// Linux service's is /var/lib/lodestar). Nothing checks that it's the
    /// right one
    #[arg(long, value_name = "PATH")]
    pub data_dir: Option<String>,
    /// The Docker network Lodestar is on
    #[arg(long, default_value = "lodestar")]
    pub network: String,
    #[arg(long, default_value = "1000")]
    pub puid: String,
    #[arg(long, default_value = "1000")]
    pub pgid: String,
    /// Send its traffic through a gluetun service generated with it
    #[arg(long, conflicts_with = "gluetun_container")]
    pub gluetun: bool,
    /// Send its traffic through the gluetun container you already run
    #[arg(long, value_name = "NAME")]
    pub gluetun_container: Option<String>,
}

fn catalogue() -> Outcome<&'static Catalogue> {
    lodestar_companions::builtin().map_err(|e| {
        Failure::Failed(format!(
            "the companion catalogue is invalid: {}",
            e.rule().code()
        ))
    })
}

fn id(s: &str) -> Outcome<CompanionId> {
    CompanionId::parse(s)
        .map_err(|e| Failure::Refused(format!("{s:?} isn't a companion id: it is {e}")))
}

fn refused(e: ManagerError) -> Failure {
    let why = match &e {
        ManagerError::Refused(Refusal::InContainer) => {
            "Lodestar runs in a container, where companions aren't installed natively. Use \
             `lodestar companion compose` and run it as its own container."
        }
        ManagerError::Refused(Refusal::NotAvailable(_)) => {
            "this release has no pinned build of it for this machine"
        }
        ManagerError::Refused(Refusal::GuidedOnly) => {
            "on Windows its installer is offered for you to run (Settings → Companions)"
        }
        ManagerError::Refused(Refusal::Confirmation) => {
            "the SHA-256 doesn't match the pinned build; run `install` without --sha256 to see it"
        }
        ManagerError::Refused(Refusal::SandboxDropped) => {
            "the sandbox on this computer is below the level you accept; run `accept-sandbox` \
             without --accept-unsandboxed to see the level here now"
        }
        ManagerError::Refused(Refusal::Unsandboxed) => {
            "it would run without a sandbox, where it could read Lodestar's data; run `install` \
             without --sha256 to see why, and add --accept-unsandboxed to accept that"
        }
        ManagerError::Step {
            code: "not_wired", ..
        } => "this version can't start companions yet, so nothing was installed",
        ManagerError::Step {
            code: crate::companions::RELEASE_IN_APP,
            ..
        } => {
            "Prowlarr is set up in Sources, so remove it in the app (Settings, Companions) \
             with Lodestar running: that takes its API key out of Sources too. Nothing was \
             removed"
        }
        ManagerError::Step {
            step: "release", ..
        } => {
            "qBittorrent (Lodestar) couldn't be taken out of Integrations, so the companion \
             wasn't removed. Companions an earlier run left running may already have been \
             stopped"
        }
        _ => "",
    };
    let msg = if why.is_empty() {
        format!("{e}")
    } else {
        format!("{why} ({})", e.code())
    };
    match e {
        ManagerError::Refused(_) => Failure::Refused(msg),
        _ => Failure::Failed(msg),
    }
}

/// The manager over the store, with the server stopped. `releasing`: a
/// removal takes the managed download client out of Integrations first, as
/// serve's does (CMP-04), so the settings are loaded; only `remove` needs
/// them.
fn open(config: &Config, releasing: bool) -> Outcome<Opened> {
    refuse_during_update_rollback(&config.data_dir)?;
    let db = config.db_path();
    // The store must be free (the server stopped); the companion lock
    // the manager takes then keeps serve's recovery out until we're done.
    StoreLock::acquire(&db)?.release()?;
    let store = Arc::new(Mutex::new(
        Store::open(&db, config.store_config()).map_err(failed("opening the store"))?,
    ));
    let settings = match releasing {
        true => Some(Arc::new(
            crate::settings::Registry::load(config, store.clone())
                .map_err(failed("loading the settings"))?,
        )),
        false => None,
    };
    let m = crate::companions::cli_manager(
        config.data_dir.clone(),
        store.clone(),
        catalogue()?,
        settings,
    )
    .map_err(|e| Failure::Failed(e.message))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(failed("starting the runtime"))?;
    // Whatever a crash interrupted is finished or undone first.
    // One companion's trouble doesn't stop the others' commands.
    for (c, r) in rt.block_on(m.recover()) {
        if let Err(e) = r {
            eprintln!(
                "{c}: couldn't finish or undo an interrupted change ({})",
                e.code()
            );
        }
    }
    Ok((m, rt, store))
}

/// What [`open`] gives: the manager, a runtime for it, and the store
/// (the downloads folder's row, CMP-02).
type Opened = (Manager, tokio::runtime::Runtime, Arc<Mutex<Store>>);

pub fn run(config: &Config, args: CompanionArgs) -> Outcome {
    match args.command {
        CompanionCommand::List => list(config),
        CompanionCommand::Install {
            id: i,
            sha256,
            downloads,
            accept_unsandboxed,
        } => install(
            config,
            &id(&i)?,
            sha256.as_deref(),
            downloads.as_deref(),
            accept_unsandboxed,
        ),
        CompanionCommand::Remove { id: i, yes } => remove(config, &id(&i)?, yes),
        CompanionCommand::AcceptSandbox {
            id: i,
            accept_unsandboxed,
        } => accept_sandbox(config, &id(&i)?, accept_unsandboxed),
        CompanionCommand::Compose(a) => {
            let running = (!cfg!(windows)).then_some(config.data_dir.as_path());
            let in_container = crate::companions::host().in_container;
            print!("{}", compose_text(catalogue()?, &a, running, in_container)?);
            Ok(())
        }
    }
}

fn list(config: &Config) -> Outcome {
    let (m, _rt, _store) = open(config, false)?;
    let installed = m.snapshot().borrow().companions.clone();
    for e in catalogue()?.entries() {
        let have = installed
            .iter()
            .find(|c| c.id == e.id)
            .and_then(|c| c.version.as_ref())
            .map_or("not installed".to_owned(), |v| format!("{v} installed"));
        let here = match m.offer(&e.id) {
            Ok(o) => format!("can install {}", o.version),
            Err(ManagerError::Refused(Refusal::Current)) => "up to date".to_owned(),
            Err(e) => format!("not installable here: {}", e.code()),
        };
        println!("{:<12} {:<16} {have}; {here}", e.id, e.name);
    }
    Ok(())
}

fn install(
    config: &Config,
    id: &CompanionId,
    sha256: Option<&str>,
    downloads: Option<&str>,
    accept_unsandboxed: bool,
) -> Outcome {
    let opened = open(config, false)?;
    let typed = Typed {
        sha256,
        downloads,
        accept_unsandboxed,
    };
    install_from(&opened, config, id, &typed, &mut std::io::stdout().lock())
}

/// What an install was given on the command line.
struct Typed<'a> {
    sha256: Option<&'a str>,
    downloads: Option<&'a str>,
    accept_unsandboxed: bool,
}

/// [`install`], over what's open, with what it says written to `out`.
fn install_from(
    (m, rt, store): &Opened,
    config: &Config,
    id: &CompanionId,
    &Typed {
        sha256,
        downloads,
        accept_unsandboxed,
    }: &Typed<'_>,
    out: &mut dyn std::io::Write,
) -> Outcome {
    let offer = m.offer(id).map_err(refused)?;
    if let Some(said) = service_folder(&offer, cfg!(target_os = "linux")) {
        writeln!(out, "{said}\n").map_err(failed("writing"))?;
    }
    // Checked before anything is shown or saved (CMP-02).
    let folder = crate::companions::downloads_rule(store, &config.data_dir, id, downloads, true)
        .map_err(|code| Failure::Refused(downloads_refusal(code)))?;
    let Some(typed) = sha256 else {
        let (shown, again) = match &folder {
            Some(f) => (
                format!("\n  downloads to {f}"),
                format!(" --downloads {}", quoted(f)),
            ),
            None => (String::new(), String::new()),
        };
        let (sandbox, accept) = sandbox_lines(offer.sandbox);
        writeln!(
            out,
            "{} {}{}\n  SHA-256 {}\n  {} bytes, licence {}{shown}{sandbox}\n\nTo install it, run:\n  lodestar companion install {} --sha256 {}{again}{accept}",
            offer.name,
            offer.version,
            offer
                .replaces
                .as_ref()
                .map_or(String::new(), |v| format!(" (replaces {v})")),
            offer.sha256.to_hex(),
            offer.size,
            offer.licence,
            offer.id,
            offer.sha256.to_hex()
        )
        .map_err(failed("writing"))?;
        return Err(Failure::Refused(
            "not confirmed: nothing was installed".into(),
        ));
    };
    // Checked ahead of saving the downloads folder, so a refused
    // confirmation writes nothing.
    let token = confirmed(&offer, typed, accept_unsandboxed)?;
    // Saved first, so the first start grants it; put back if the
    // install fails.
    let before = match &folder {
        Some(f) => Some(
            crate::companions::save_downloads(store, id, Some(f))
                .map_err(|()| Failure::Failed("couldn't save the downloads folder".into()))?,
        ),
        None => None,
    };
    let v = rt.block_on(m.install(&token)).map_err(|e| {
        if let Some(prev) = &before
            && crate::companions::save_downloads(store, id, prev.as_deref()).is_err()
        {
            eprintln!("couldn't put the saved downloads folder back");
        }
        refused(e)
    })?;
    writeln!(out, "{} {v} is installed.", offer.name).map_err(failed("writing"))
}

/// The install token for what `offer` showed and you typed: the SHA-256
/// you confirmed and `--accept-unsandboxed` as given. Where the sandbox
/// level is `none`, it's refused without that flag.
fn confirmed(
    offer: &Offer,
    typed: &str,
    accept_unsandboxed: bool,
) -> Result<InstallToken, Failure> {
    let sha = Sha256::parse_hex(typed.trim())
        .map_err(|_| Failure::Refused("--sha256 must be 64 hexadecimal digits".into()))?;
    if offer.sandbox.level == Level::None && !accept_unsandboxed {
        return Err(refused(Refusal::Unsandboxed.into()));
    }
    Ok(InstallToken {
        id: offer.id.clone(),
        version: offer.version.clone(),
        sha256: sha,
        accept_unsandboxed,
    })
}

/// The sandbox lines the `install` confirmation shows, and what the
/// suggested command adds: a warning wherever the sandbox isn't full, and
/// `--accept-unsandboxed` where there's none.
fn sandbox_lines(s: Sandboxed) -> (String, &'static str) {
    match s.level {
        Level::Full => (
            format!(
                "\n  sandbox: on ({}): it can't reach Lodestar's data",
                s.reason
            ),
            "",
        ),
        Level::Partial => (
            format!(
                "\n  sandbox: partly on ({})\n\nWarning: it runs under Lodestar's own account. \
                 Its sandbox keeps it out of Lodestar's files, but this computer can't cover \
                 everything, so it might reach Lodestar's data another way. To keep it fully \
                 apart, install it yourself under another account and add it in the app by its \
                 address.",
                s.reason
            ),
            "",
        ),
        Level::None => (
            format!(
                "\n  sandbox: off ({})\n\nWarning: it runs under Lodestar's own account with no \
                 sandbox, so it could read Lodestar's data, including its saved passwords and \
                 keys. To keep it apart, install it yourself under another account and add it \
                 in the app by its address.",
                s.reason
            ),
            " --accept-unsandboxed",
        ),
    }
}

/// `accept-sandbox`: shows the level the install was confirmed at and the
/// level here; with `--accept-unsandboxed`, records the level shown.
fn accept_sandbox(config: &Config, id: &CompanionId, accept_unsandboxed: bool) -> Outcome {
    let (m, _rt, _store) = open(config, false)?;
    let status = m
        .sandbox_status(id)
        .map_err(refused)?
        .ok_or_else(|| refused(Refusal::NotInstalled.into()))?;
    let now = m.sandbox();
    println!("{}", sandbox_drop_text(id, status, now, accept_unsandboxed));
    if !status.held || !accept_unsandboxed {
        return Ok(());
    }
    // The level just printed is the one recorded; refused if this
    // computer has gone lower since.
    m.accept_sandbox(id, now.level).map_err(refused)?;
    println!(
        "Accepted. {id} starts with a sandbox level of {} the next time Lodestar starts.",
        now.level.code()
    );
    Ok(())
}

/// What `accept-sandbox` shows before anything is written: the confirmed
/// level and this computer's, the warning for the level here, and the
/// command that accepts it.
fn sandbox_drop_text(
    id: &CompanionId,
    status: SandboxStatus,
    now: Sandboxed,
    accepting: bool,
) -> String {
    let confirmed = status.confirmed.map_or("unreadable", |l| l.code());
    if !status.held {
        return format!(
            "{id}: installed with sandbox level {}, and this computer gives {} ({}). It isn't \
             held, so there's nothing to accept.",
            status.confirmed.map_or("(not recorded yet)", |l| l.code()),
            now.level.code(),
            now.reason
        );
    }
    let (lines, _) = sandbox_lines(now);
    let next = if accepting {
        String::new()
    } else {
        format!(
            "\n\nIt isn't started until you accept this level. To accept it, run:\n  \
             lodestar companion accept-sandbox {id} --accept-unsandboxed"
        )
    };
    format!(
        "{id} wasn't started: its sandbox level dropped (sandbox_level_dropped).\n  installed \
         with: {confirmed}\n  this computer now: {}{lines}{next}",
        now.level.code()
    )
}

/// What a first install of qBittorrent says ahead of its downloads folder
/// on Linux. The server is stopped while this command runs, and a shell can
/// write where the packaged service can't, so it answers for the service in
/// words: what this process sees says nothing of it.
fn service_folder(offer: &Offer, linux: bool) -> Option<&'static str> {
    let asked = offer.id.as_str() == lodestar_companions::configure::qbittorrent::ID
        && offer.replaces.is_none();
    (linux && asked).then_some(
        "This checks the downloads folder as you can see it. Lodestar checks it again when it \
         runs, and its Linux service can't save downloads outside its own folder yet, unless you \
         opened one to it. If you use the service, add your own qBittorrent in Settings, \
         Companions, Companions you already run, or run it as a container. For that, this shows \
         what to do, with your own folders in place of these:\n  \
         lodestar companion compose qbittorrent --config-dir /srv/qbittorrent --downloads \
         /srv/downloads --data-dir /var/lib/lodestar",
    )
}

/// The sentence for a downloads folder the install refuses (CMP-02).
fn downloads_refusal(code: &str) -> String {
    match code {
        "downloads_required" => "qBittorrent needs a downloads folder: add --downloads with an \
             existing folder outside Lodestar's data folder, like /srv/downloads"
            .into(),
        "takes_no_downloads" => "only qBittorrent takes --downloads".into(),
        "downloads_not_found" => "--downloads: Lodestar can't see that folder; check the path, \
             that it exists and that Lodestar may open it"
            .into(),
        "downloads_overlap_data" => "--downloads: that folder overlaps Lodestar's data folder; \
             choose one outside it"
            .into(),
        "downloads_inside_companion" => "--downloads: that folder is inside qBittorrent's own \
             folder, which removing it deletes; choose one outside it"
            .into(),
        "downloads_not_writable" => "--downloads: Lodestar can't write to that folder; check who \
             may write to it (the guide's section 8.5)"
            .into(),
        _ => "--downloads: give a full path like /srv/downloads, using only letters, digits, \
             spaces and - _ . (not a system folder, a home folder, a folder that holds one or a hidden folder in one; a \
             folder inside it, like Downloads, is fine)"
            .into(),
    }
}

/// `p` as one shell word.
pub(crate) fn quoted(p: &str) -> String {
    match p
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        true => p.to_owned(),
        false => format!("'{}'", p.replace('\'', "'\\''")),
    }
}

fn remove(config: &Config, id: &CompanionId, yes: bool) -> Outcome {
    let (m, rt, store) = open(config, true)?;
    let plan = m.removal(id).map_err(refused)?;
    // Kept: the downloads folder is outside the companion's (CMP-02).
    let kept = crate::companions::downloads_row(&store, id).map_or(String::new(), |d| {
        format!("It keeps the downloads folder {}.\n", d.display())
    });
    let list = || {
        let mut s = format!(
            "  the folder {} and everything in it\n",
            plan.folder.display()
        );
        if id.as_str() == lodestar_companions::configure::qbittorrent::ID {
            s.push_str(
                "  the download client qBittorrent (Lodestar) in Integrations, if it's there\n",
            );
        }
        for r in &plan.rows {
            s.push_str(&format!("  the setting {r}, if it's there\n"));
        }
        s
    };
    if !yes {
        println!(
            "Removing {id} deletes:\n{}{kept}\nTo remove it, run:\n  lodestar companion remove {id} --yes",
            list()
        );
        return Err(Failure::Refused(
            "not confirmed: nothing was removed".into(),
        ));
    }
    // A companion an earlier run left running is stopped before its
    // folder goes. Only once this process holds the companion lock
    // (`open`): serve supervises only while it holds it, so no companion
    // here has a live supervisor.
    if let Err(e) = lodestar_companions::supervise::pidfile::kill_orphans(&config.data_dir) {
        eprintln!("couldn't check for companions left running: {e}");
    }
    rt.block_on(m.remove(id)).map_err(refused)?;
    println!("Removed {id}. Deleted:\n{}{kept}", list());
    Ok(())
}

/// The compose service for `a`. `running` is this instance's own data
/// folder, which no folder may overlap (none on Windows, where it's a
/// drive path no host folder can name); in a container it's the
/// container's path, so `--data-dir` is required there (CMP-03).
fn compose_text(
    catalogue: &Catalogue,
    a: &ComposeArgs,
    running: Option<&std::path::Path>,
    in_container: bool,
) -> Outcome<String> {
    fn bad(what: &'static str) -> impl Fn(lodestar_companions::inputs::InputError) -> Failure {
        move |e| Failure::Refused(format!("{what}: it is {e}"))
    }
    let path = |p: &Option<String>, what: &'static str| {
        p.as_deref()
            .map(HostPath::parse)
            .transpose()
            .map_err(bad(what))
    };
    let route = match (&a.gluetun_container, a.gluetun) {
        (Some(n), _) => {
            Route::ExistingGluetun(ContainerName::parse(n).map_err(bad("--gluetun-container"))?)
        }
        (None, true) => Route::Gluetun,
        (None, false) => Route::Direct,
    };
    let input = ServiceInput {
        puid: Puid::parse(&a.puid).map_err(bad("--puid"))?,
        pgid: Pgid::parse(&a.pgid).map_err(bad("--pgid"))?,
        network: NetworkName::parse(&a.network).map_err(bad("--network"))?,
        route,
        paths: Paths {
            config: path(&a.config_dir, "--config-dir")?,
            downloads: path(&a.downloads, "--downloads")?,
        },
        publish: Vec::new(),
        data: data_folders(a, running, in_container)?,
        // Other companions' folders are kept by the server's own
        // templates; the command line sees none of them.
        taken: Vec::new(),
        files: Vec::new(),
        gluetun_paths: None,
    };
    let id = id(&a.id)?;
    if in_container {
        compose::compose(catalogue, &id, &input)
    } else {
        compose::compose_native(catalogue, &id, &input)
    }
    .map_err(|e| Failure::Refused(e.to_string()))
}

/// Lodestar's data folders on the host, which no companion folder may
/// overlap: its own when it runs natively, and `--data-dir`.
fn data_folders(
    a: &ComposeArgs,
    running: Option<&std::path::Path>,
    in_container: bool,
) -> Outcome<DataFolders> {
    let mut data = DataFolders::none();
    let given = a.data_dir.as_deref().filter(|d| !d.is_empty());
    if !in_container && let Some(r) = running {
        match DataFolder::from_running(r) {
            Ok(own) => data = data.with(own),
            // This account can't see it, as with the Linux service's, or has
            // none: the one you give stands for it, as in a container.
            Err(compose::TemplateError::DataFolderUnreadable) if given.is_some() => {}
            Err(e) => {
                return Err(Failure::Failed(format!(
                    "Lodestar's data folder couldn't be read: {e}. Add --data-dir with it (the \
                     Linux service's is /var/lib/lodestar)"
                )));
            }
        }
    }
    match given {
        Some(d) => Ok(data.with(
            DataFolder::parse(d).map_err(|e| Failure::Refused(format!("--data-dir: it is {e}")))?,
        )),
        None if in_container => Err(Failure::Refused(
            "Lodestar runs in a container, so it can't see where its data is on the host. Add \
             --data-dir with the host folder mapped to /data (on Unraid, the Data path in \
             Lodestar's template, /mnt/cache/appdata/lodestar by default), so no companion \
             folder can overlap it."
                .into(),
        )),
        None => Ok(data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::settings::integrations::Integrations;
    use lodestar_api::settings::SettingsApi;

    fn config(dir: &std::path::Path) -> Config {
        let data = dir.to_string_lossy().into_owned();
        let mut c =
            Config::load(None, |k| (k == "LODESTAR_DATA_DIR").then(|| data.clone())).unwrap();
        c.data_dir = dir.to_path_buf();
        c
    }

    fn registry(c: &Config) -> (Arc<Mutex<Store>>, crate::settings::Registry) {
        let store = Arc::new(Mutex::new(
            Store::open(c.db_path(), c.store_config()).unwrap(),
        ));
        let r = crate::settings::Registry::load(c, store.clone()).unwrap();
        (store, r)
    }

    /// A qBittorrent serve installed and handed over: its journal says
    /// it's installed, and Integrations holds the managed client next to
    /// one of yours.
    fn handed_over(c: &Config) -> CompanionId {
        let home = c.data_dir.join("companions/qbittorrent");
        std::fs::create_dir_all(&home).unwrap();
        lodestar_companions::state::save(
            &home,
            &lodestar_companions::state::Record {
                installed: Some(lodestar_companions::Version::parse("5.1.2").unwrap()),
                op: None,
            },
        )
        .unwrap();
        let (_store, r) = registry(c);
        let mine = serde_json::json!({"id": "home", "name": "Home", "kind": "qbittorrent",
            "url": "http://10.0.0.2:8080/", "password": "hunter2hunter2"});
        r.save(
            serde_json::from_value(serde_json::json!({"integrations": {"clients": [mine]}}))
                .unwrap(),
        )
        .unwrap();
        crate::companion_wiring::save_managed_client(&r, 8080);
        assert_eq!(r.subscribe::<Integrations>().borrow().clients.len(), 2);
        CompanionId::parse("qbittorrent").unwrap()
    }

    /// CMP-04: `remove --yes` takes the managed download client out of
    /// Integrations, as serve's removal does, and keeps yours. Before, the
    /// CLI's manager released nothing, so the entry and its sealed
    /// password stayed and a new install was refused
    /// `managed_client_in_use`.
    #[test]
    fn remove_takes_the_managed_client_out_of_integrations() {
        let dir = tempfile::tempdir().unwrap();
        let c = config(dir.path());
        let qbt = handed_over(&c);
        remove(&c, &qbt, true).unwrap();
        assert!(!c.data_dir.join("companions/qbittorrent").exists());
        let (_store, r) = registry(&c);
        let now = r.subscribe::<Integrations>().borrow().clone();
        assert!(
            now.client(crate::companion_wiring::MANAGED_CLIENT)
                .is_none()
        );
        assert!(now.client("home").is_some());
    }

    /// CMP-04: while another process holds the companions (serve, which
    /// supervises them only while it holds that lock), the CLI changes
    /// nothing: no companion is killed (a run record would be removed),
    /// nothing is deleted, and the managed client stays.
    #[test]
    fn remove_refuses_while_serve_holds_the_companions() {
        let dir = tempfile::tempdir().unwrap();
        let c = config(dir.path());
        let qbt = handed_over(&c);
        // Only the companion lock is held, over a store of its own: the
        // CLI's store lock is free, so the refusal is the companion lock's.
        let other = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            Store::open(other.path().join("db"), Default::default()).unwrap(),
        ));
        let held =
            crate::companions::manager(c.data_dir.clone(), store, catalogue().unwrap()).unwrap();
        let run = lodestar_companions::supervise::pidfile::run_dir(&c.data_dir);
        std::fs::create_dir_all(&run).unwrap();
        let record = run.join("qbittorrent.json");
        std::fs::write(&record, "{}").unwrap();
        assert!(remove(&c, &qbt, true).is_err());
        assert!(record.exists());
        assert!(c.data_dir.join("companions/qbittorrent").exists());
        drop(held);
        let (_store, r) = registry(&c);
        assert!(
            r.subscribe::<Integrations>()
                .borrow()
                .client(crate::companion_wiring::MANAGED_CLIENT)
                .is_some()
        );
    }

    /// CMP-05: a Prowlarr the Prowlarr source still uses (its marked
    /// address and a key) isn't removed by the command line, which can't
    /// write the source as the running server does; it says to remove it
    /// in the app. Your own Prowlarr's address, even on the same loopback
    /// port with no marker, or a source whose key is already gone, doesn't
    /// hold it.
    #[test]
    fn remove_leaves_a_prowlarr_its_source_uses_to_the_app() {
        let installed = |c: &Config| {
            let home = c.data_dir.join("companions/prowlarr");
            std::fs::create_dir_all(&home).unwrap();
            lodestar_companions::state::save(
                &home,
                &lodestar_companions::state::Record {
                    installed: Some(lodestar_companions::Version::parse("1.0.0").unwrap()),
                    op: None,
                },
            )
            .unwrap();
            home
        };
        // (address, marker, key stored, refused)
        let cases = [
            (
                "http://127.0.0.1:9696",
                Some("http://127.0.0.1:9696"),
                true,
                true,
            ),
            ("http://127.0.0.1:9696", None, true, false),
            (
                "http://indexer.lan:9696",
                Some("http://127.0.0.1:9696"),
                true,
                false,
            ),
            (
                "http://127.0.0.1:9696",
                Some("http://127.0.0.1:9696"),
                false,
                false,
            ),
        ];
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        for (url, marker, key, refuse) in cases {
            let dir = tempfile::tempdir().unwrap();
            let c = config(dir.path());
            let home = installed(&c);
            {
                let (store, _r) = registry(&c);
                let config = serde_json::json!({"url": url, "manager": "prowlarr", "agents": 3});
                let mut s = store.lock().unwrap();
                s.update_settings_text(&[("sources.config.prowlarr", &config.to_string())], &[])
                    .unwrap();
                if let Some(m) = marker {
                    s.update_settings_text(&[(crate::companion_wiring::SOURCE_MARKER, m)], &[])
                        .unwrap();
                }
                if key {
                    s.update_settings_raw(&[("sources.secret.prowlarr/api_key", b"sealed")], &[])
                        .unwrap();
                }
            }
            let r = remove(&c, &prowlarr, true);
            match refuse {
                true => {
                    assert!(
                        matches!(&r, Err(Failure::Failed(m)) if m.contains("remove it in the app")),
                        "{url} {marker:?} {key}: {r:?}"
                    );
                    assert!(home.exists());
                }
                false => {
                    assert!(r.is_ok(), "{url} {marker:?} {key}: {r:?}");
                    assert!(!home.exists());
                }
            }
            // An address changed since clears the marker (runner's I5).
            if url != marker.unwrap_or(url) {
                let (store, _r) = registry(&c);
                let (_, left) = crate::companion_wiring::source_and_marker(&store).unwrap();
                assert_eq!(left, None, "{url} {marker:?}");
            }
        }
    }

    /// CMP-02: `remove --yes` clears qBittorrent's downloads folder row
    /// and leaves the folder and what's in it.
    #[test]
    fn remove_keeps_the_downloads_folder() {
        let dir = tempfile::tempdir().unwrap();
        let c = config(dir.path());
        let qbt = handed_over(&c);
        let downloads = tempfile::tempdir().unwrap();
        std::fs::write(downloads.path().join("film.mkv"), "x").unwrap();
        let folder = downloads.path().to_str().unwrap();
        let key = lodestar_companions::guided::downloads_key(&qbt);
        {
            let (store, _r) = registry(&c);
            crate::companions::save_downloads(&store, &qbt, Some(folder)).unwrap();
        }
        remove(&c, &qbt, true).unwrap();
        let (store, _r) = registry(&c);
        assert_eq!(store.lock().unwrap().setting_text(&key).unwrap(), None);
        assert!(downloads.path().join("film.mkv").exists());
    }

    fn an_offer(level: Level, reason: &'static str) -> Offer {
        Offer {
            id: CompanionId::parse("qbittorrent").unwrap(),
            name: "qBittorrent".into(),
            version: lodestar_companions::inputs::Version::parse("5.0.4").unwrap(),
            sha256: Sha256::parse_hex(&"ab".repeat(32)).unwrap(),
            size: 1,
            licence: "GPL-2.0-or-later".into(),
            replaces: None,
            sandbox: Sandboxed { level, reason },
        }
    }

    /// The service's limit is told of only where a folder is asked for: the
    /// first install of qBittorrent, on Linux.
    #[test]
    fn the_services_limit_is_said_ahead_of_the_folder() {
        let offer = |id: &str, replaces: Option<&str>| Offer {
            id: CompanionId::parse(id).unwrap(),
            replaces: replaces.map(|v| lodestar_companions::inputs::Version::parse(v).unwrap()),
            ..an_offer(Level::Full, "landlock")
        };
        assert!(service_folder(&offer("qbittorrent", None), true).is_some());
        for (o, linux) in [
            (offer("qbittorrent", None), false),
            (offer("qbittorrent", Some("5.0.0")), true),
            (offer("prowlarr", None), true),
        ] {
            assert_eq!(service_folder(&o, linux), None);
        }
    }

    /// The command it gives is one that this program takes: it prints a
    /// Compose service, with how a Lodestar on this computer reaches it.
    #[test]
    fn the_command_it_gives_is_accepted() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            command: CompanionCommand,
        }
        let said = service_folder(&an_offer(Level::Full, "landlock"), true).unwrap();
        let line = said
            .lines()
            .find_map(|l| l.trim().strip_prefix("lodestar "))
            .unwrap();
        // `companion` stands for the program's name here.
        let parsed =
            Line::try_parse_from(line.split(' ')).unwrap_or_else(|e| panic!("{line}: {e}"));
        let CompanionCommand::Compose(a) = parsed.command else {
            panic!("{line}");
        };
        // Typed by somebody who can't see the service's data folder.
        let unseen = std::path::Path::new("/no/such/folder");
        let text =
            compose_text(catalogue().unwrap(), &a, Some(unseen), false).unwrap_or_else(|e| {
                let (Failure::Refused(why) | Failure::Failed(why)) = e;
                panic!("{why}")
            });
        assert!(text.contains("\"source\": \"/srv/downloads\""), "{text}");
        assert!(text.contains("127.0.0.1:8080:8080"), "{text}");
        assert!(text.contains("docker network create lodestar"), "{text}");
        // In a container Lodestar is on that network itself.
        let there = compose_text(catalogue().unwrap(), &a, None, true);
        assert!(there.is_ok_and(|t| !t.contains("network create")));
        // The folder it's given is kept out of, and without it it's refused.
        let mut inside = a;
        inside.config_dir = Some("/var/lib/lodestar/companions/x".into());
        let r = compose_text(catalogue().unwrap(), &inside, Some(unseen), false);
        assert!(matches!(r, Err(Failure::Refused(_))), "{r:?}");
        inside.config_dir = Some("/srv/qbittorrent".into());
        inside.data_dir = None;
        let r = compose_text(catalogue().unwrap(), &inside, Some(unseen), false);
        assert!(
            matches!(&r, Err(Failure::Failed(m)) if m.contains("--data-dir")),
            "{r:?}"
        );
    }

    /// `install` says so ahead of everything else, also ahead of refusing
    /// the folder it was given.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_install_says_it_first() {
        let t = tempfile::tempdir().unwrap();
        let c = config(t.path());
        let store = Arc::new(Mutex::new(
            Store::open(c.db_path(), c.store_config()).unwrap(),
        ));
        let m = crate::companions::test_manager(t.path(), store.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let opened = (m, rt, store);
        let said = |id: &str, downloads: Option<&str>| {
            let mut out = Vec::new();
            let typed = Typed {
                sha256: None,
                downloads,
                accept_unsandboxed: false,
            };
            let id = CompanionId::parse(id).unwrap();
            let r = install_from(&opened, &c, &id, &typed, &mut out);
            assert!(
                matches!(r, Err(Failure::Refused(_))),
                "nothing is installed"
            );
            String::from_utf8(out).unwrap()
        };
        let notice = "This checks the downloads folder as you can see it.";
        assert!(said("qbittorrent", None).starts_with(notice));
        assert!(said("qbittorrent", Some("/no/such/folder")).starts_with(notice));
        let prowlarr = said("prowlarr", None);
        assert!(prowlarr.starts_with("Prowlarr "), "{prowlarr}");
    }

    /// The confirmation names the sandbox level, warns wherever it isn't
    /// full, and asks for `--accept-unsandboxed` only where there's none.
    #[test]
    fn the_install_confirmation_shows_the_sandbox_level() {
        let at = |level, reason| sandbox_lines(Sandboxed { level, reason });
        let (full, add) = at(Level::Full, "landlock");
        assert!(full.contains("sandbox: on (landlock)"), "{full}");
        assert!(!full.contains("Warning"), "{full}");
        assert_eq!(add, "");
        let (partial, add) = at(Level::Partial, "landlock_no_scopes");
        assert!(partial.contains("sandbox: partly on"), "{partial}");
        assert!(partial.contains("Warning: it runs under Lodestar's own account"));
        assert_eq!(add, "");
        let (none, add) = at(Level::None, "no_safe_wrapper");
        assert!(none.contains("sandbox: off (no_safe_wrapper)"), "{none}");
        assert!(none.contains("could read Lodestar's data"), "{none}");
        assert_eq!(add, " --accept-unsandboxed");
    }

    /// X-companion-sandbox-start: `accept-sandbox` shows the level the
    /// install was confirmed at and this computer's before anything is
    /// written, and how to accept; one that isn't held has nothing to
    /// accept.
    #[test]
    fn accept_sandbox_shows_both_levels_first() {
        let id = CompanionId::parse("qbittorrent").unwrap();
        let now = Sandboxed {
            level: Level::None,
            reason: "landlock_unavailable",
        };
        let held = SandboxStatus {
            confirmed: Some(Level::Full),
            held: true,
        };
        let shown = sandbox_drop_text(&id, held, now, false);
        assert!(shown.contains("sandbox_level_dropped"), "{shown}");
        assert!(shown.contains("installed with: full"), "{shown}");
        assert!(shown.contains("this computer now: none"), "{shown}");
        assert!(shown.contains("could read Lodestar's data"), "{shown}");
        assert!(
            shown.contains("lodestar companion accept-sandbox qbittorrent --accept-unsandboxed"),
            "{shown}"
        );
        // Accepting, the levels are shown without the command.
        let accepting = sandbox_drop_text(&id, held, now, true);
        assert!(accepting.contains("installed with: full"), "{accepting}");
        assert!(!accepting.contains("To accept it"), "{accepting}");
        // A record that can't be read says so.
        let unreadable = SandboxStatus {
            confirmed: None,
            held: true,
        };
        let shown = sandbox_drop_text(&id, unreadable, now, false);
        assert!(shown.contains("installed with: unreadable"), "{shown}");
        // Not held: nothing to accept.
        let fine = SandboxStatus {
            confirmed: Some(Level::Partial),
            held: false,
        };
        let shown = sandbox_drop_text(
            &id,
            fine,
            Sandboxed {
                level: Level::Full,
                reason: "landlock",
            },
            true,
        );
        assert!(shown.contains("nothing to accept"), "{shown}");
        assert!(
            shown.contains("installed with sandbox level partial"),
            "{shown}"
        );
    }

    /// The token carries `--accept-unsandboxed` exactly as given, and with
    /// no sandbox it's refused without the flag.
    #[test]
    fn the_install_token_carries_the_flag_as_given() {
        let typed = format!(" {} ", "ab".repeat(32));
        for (level, reason) in [
            (Level::Full, "landlock"),
            (Level::Partial, "landlock_no_scopes"),
            (Level::None, "no_safe_wrapper"),
        ] {
            let o = an_offer(level, reason);
            let t = confirmed(&o, &typed, true).unwrap_or_else(|_| panic!("{reason}"));
            assert!(t.accept_unsandboxed);
            assert_eq!((t.version, t.sha256), (o.version.clone(), o.sha256));
            if level != Level::None {
                let t = confirmed(&o, &typed, false).unwrap_or_else(|_| panic!("{reason}"));
                assert!(!t.accept_unsandboxed);
            }
        }
        let Err(Failure::Refused(why)) =
            confirmed(&an_offer(Level::None, "no_safe_wrapper"), &typed, false)
        else {
            panic!("not refused");
        };
        assert!(why.contains("--accept-unsandboxed"), "{why}");
        assert!(matches!(
            confirmed(&an_offer(Level::Full, "landlock"), "nope", true),
            Err(Failure::Refused(_))
        ));
    }

    #[test]
    fn an_unconfirmed_unsandboxed_install_says_how_to_accept() {
        let Failure::Refused(why) = refused(Refusal::Unsandboxed.into()) else {
            panic!("not a refusal");
        };
        assert!(why.contains("--accept-unsandboxed"), "{why}");
    }

    #[test]
    fn a_suggested_command_quotes_the_folder() {
        assert_eq!(quoted("/srv/down_loads-1.x"), "/srv/down_loads-1.x");
        assert_eq!(quoted("/srv/my films"), "'/srv/my films'");
        assert_eq!(quoted("/srv/it's"), "'/srv/it'\\''s'");
    }

    fn args(id: &str) -> ComposeArgs {
        ComposeArgs {
            id: id.into(),
            config_dir: Some("/srv/qbittorrent".into()),
            downloads: Some("/srv/downloads".into()),
            network: "lodestar".into(),
            puid: "1000".into(),
            pgid: "1000".into(),
            gluetun: false,
            gluetun_container: None,
            data_dir: None,
        }
    }

    /// CMP-03: `compose` keeps every folder out of Lodestar's data folder:
    /// its own when it runs natively (before, the command line checked
    /// none), and `--data-dir`, which a container requires. (The overlap
    /// rule is the generator's own: `lodestar-companions`' tests.)
    #[cfg(unix)]
    #[test]
    fn compose_keeps_out_of_lodestars_data_folder() {
        let data = tempfile::Builder::new().prefix("t").tempdir().unwrap();
        let real = std::fs::canonicalize(data.path()).unwrap();
        let folders = |a: &ComposeArgs, running, in_container| {
            format!("{:?}", data_folders(a, running, in_container).unwrap())
        };
        let own = DataFolders::none().with(DataFolder::from_running(&real).unwrap());
        let mut a = args("qbittorrent");
        assert_eq!(folders(&a, Some(&real), false), format!("{own:?}"));
        a.data_dir = Some("/srv/lodestar".into());
        let given = DataFolder::parse("/srv/lodestar").unwrap();
        assert_eq!(
            folders(&a, Some(&real), false),
            format!("{:?}", own.with(given.clone()))
        );
        // In a container its own path is the container's: only yours.
        assert_eq!(
            folders(&a, Some(&real), true),
            format!("{:?}", DataFolders::none().with(given))
        );
        // Required there, before anything is built.
        let none = args("qbittorrent");
        let r = compose_text(catalogue().unwrap(), &none, Some(&real), true);
        assert!(
            matches!(&r, Err(Failure::Refused(m)) if m.contains("--data-dir")),
            "{r:?}"
        );
    }

    #[test]
    fn compose_refuses_bad_input_and_unknown_companions() {
        let mut a = args("qbittorrent");
        a.puid = "x".into();
        assert!(matches!(
            compose_text(catalogue().unwrap(), &a, None, false),
            Err(Failure::Refused(_))
        ));
        assert!(matches!(
            compose_text(catalogue().unwrap(), &args("Nope!"), None, false),
            Err(Failure::Refused(_))
        ));
        // The catalogue's images aren't pinned in this release, so nothing
        // is rendered: an image is never written without its digest.
        if lodestar_companions::builtin()
            .unwrap()
            .get("qbittorrent")
            .unwrap()
            .renderable()
            .is_err()
        {
            assert!(matches!(
                compose_text(catalogue().unwrap(), &args("qbittorrent"), None, false),
                Err(Failure::Refused(_))
            ));
        }
    }
}
