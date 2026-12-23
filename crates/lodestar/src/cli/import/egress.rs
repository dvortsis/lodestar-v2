//! `lodestar import egress`: the Bitmagnet importer's network route, and
//! the login for its SOCKS5 proxy.
//!
//! - `show` prints the saved route and whether a login is saved, never the
//!   login. It only reads, so it's safe while the server runs.
//! - `set` saves a route: `direct`, or `socks5 <host> <port>
//!   <auto|proxy|local>`, the text every source's network route is saved
//!   as. With `--login-file <path|->` it also saves the proxy's user name
//!   and password, read from a file (or standard input), one per line,
//!   and sealed with the install's key file as every source's login is.
//!   Neither ever comes from the command line. A SOCKS5 route saved
//!   without one keeps a login already saved; `--no-login` removes it. A
//!   direct route removes it.
//! - `clear` removes the route and the login.
//!
//! `set` and `clear` hold the store exclusively, as the other writing
//! verbs do, so they refuse while the server runs.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use clap::{Args, Subcommand};
use lodestar_integrations::secret::Secret;
use lodestar_integrations::secret::Zeroizing;
use lodestar_pipeline::control::EgressSetting;
use lodestar_sources::consent::{self, SOCKS5_PASSWORD, SOCKS5_USERNAME, SourceCredentials};
use lodestar_sources_importers::bitmagnet;
use lodestar_store::{SourceSetting, Store};
use serde_json::json;

use super::super::util::{Failure, Outcome, failed};
use crate::config::Config;

/// The largest login file read: a user name and a password of at most
/// 255 bytes each, with room for line endings.
const MAX_LOGIN_FILE: u64 = 1024;

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum EgressAction {
    /// Show the importer's route and whether a proxy login is saved (never
    /// the login; only reads; safe while the server runs)
    Show {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Save the importer's route: `direct`, or `socks5 HOST PORT
    /// auto|proxy|local` (server stopped)
    Set {
        /// `direct`, or `socks5 HOST PORT DNS`, where DNS says where names
        /// are looked up: on the proxy (`proxy`, or `auto`) or on this
        /// machine (`local`)
        #[arg(value_name = "ROUTE", required = true, num_args = 1..=4)]
        route: Vec<String>,
        #[command(flatten)]
        login: LoginArgs,
    },
    /// Remove the importer's route and its proxy login (server stopped)
    Clear,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub struct LoginArgs {
    /// The SOCKS5 proxy's user name and password, one per line, from this
    /// file, or from standard input with `-`. Keep the file readable only
    /// by you (chmod 600), or pipe it in: they never go on the command line
    #[arg(long, value_name = "PATH|-", conflicts_with = "no_login")]
    pub login_file: Option<PathBuf>,
    /// Remove a saved proxy login
    #[arg(long)]
    pub no_login: bool,
}

/// What a login file that others can read says (only Unix checks).
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) const LOGIN_FILE_OPEN: &str = "the login file can be read by other users of this \
     computer, so it wasn't used. Make it readable only by you (chmod 600 FILE), or pipe the \
     login in with --login-file -";

/// What a login file that can't be opened says. It never names the
/// file: the path may be a password typed in the wrong place.
pub(super) const LOGIN_FILE_UNREADABLE: &str = "the login file can't be read";

/// What a login file that isn't a file or a pipe says.
pub(super) const LOGIN_FILE_KIND: &str =
    "the login file must be a regular file or a pipe, readable only by you";

/// What standard input that can't be read says.
const LOGIN_STDIN_UNREADABLE: &str = "the login can't be read from standard input";

/// How long standard input may stay silent before the command says it's
/// waiting for a login.
const SAY_WAITING_AFTER: Duration = Duration::from_secs(2);

/// What a wait for standard input says.
const LOGIN_STDIN_WAITING: &str = "Waiting for the login on standard input. If you didn't pipe \
     it in, press Ctrl-C, or Ctrl-D in Docker: a password typed here would show on your screen.";

/// What standard input that's a terminal says.
pub(super) const LOGIN_STDIN_TERMINAL: &str = "standard input is a terminal, where the \
     password would show as you type it: pipe the login in, or give a file readable only by you";

/// What a login with a direct route says.
const LOGIN_NEEDS_SOCKS: &str =
    "a proxy login goes with a SOCKS5 route: `set socks5 HOST PORT DNS --login-file …`";

/// What a route the reader can't decode says. It doesn't quote the text.
pub(super) const NOT_A_ROUTE: &str = "that isn't a route: give `direct`, or `socks5 HOST PORT \
     DNS` with DNS one of auto, proxy, local";

/// What a SOCKS5 route to another proxy, with a login saved for the one
/// before, says.
pub(super) const LOGIN_FOR_ANOTHER_PROXY: &str = "the saved proxy login is for another proxy, \
     so it isn't kept for this one: give this proxy's login with --login-file, or --no-login";

/// What a login file that isn't a user name and a password says. Never
/// quotes what it read.
const LOGIN_FILE_SHAPE: &str = "the login must be two lines, the proxy's user name and then \
     its password, each 1 to 255 bytes of text, and nothing else";

pub fn run(config: &Config, action: EgressAction) -> Outcome {
    match action {
        EgressAction::Show { json } => show(config, json),
        EgressAction::Set { route, login } => {
            let login = match &login.login_file {
                Some(path) if path.as_os_str() == "-" => Change::Save(login_from_stdin()?),
                Some(path) => Change::Save(login_from_file(path)?),
                None if login.no_login => Change::Remove,
                None => Change::Keep,
            };
            set(config, &route.join(" "), login)
        }
        EgressAction::Clear => save(config, None, Change::Remove),
    }
}

/// What a `set` does to a saved login.
pub(super) enum Change {
    Keep,
    Remove,
    Save(Login),
}

/// A user name and password read for the proxy. `Debug` never prints them.
pub(super) struct Login {
    username: Secret,
    password: Secret,
}

/// Tests: the login's two values, to compare two reads.
#[cfg(test)]
pub(super) fn login_parts(l: &Login) -> (String, String) {
    (
        l.username.expose().to_owned(),
        l.password.expose().to_owned(),
    )
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login(…)")
    }
}

/// Saves `text` as the importer's route, with `login`'s change.
pub(super) fn set(config: &Config, text: &str, login: Change) -> Outcome {
    // The route's own reader decodes it: text it can't read is never
    // stored.
    // Not quoted back: a word typed in the wrong place could be a password.
    let setting =
        EgressSetting::decode(text).ok_or_else(|| Failure::Refused(NOT_A_ROUTE.into()))?;
    let login = match (&setting, login) {
        (EgressSetting::Direct, Change::Save(_)) => {
            return Err(Failure::Refused(LOGIN_NEEDS_SOCKS.into()));
        }
        // A direct route has no proxy to sign in to.
        (EgressSetting::Direct, _) => Change::Remove,
        (EgressSetting::Socks5(_), login) => login,
    };
    save(config, Some(&setting), login)
}

/// Whether a saved login may stay with `new`: only for the proxy it was
/// saved for (the same host and port), so it's never sent to another one.
fn keeps_login(store: &Store, new: &EgressSetting) -> Outcome<bool> {
    let names = store
        .source_secret_names(bitmagnet::ADAPTER)
        .map_err(failed("reading the importer's proxy login"))?;
    if names.is_empty() {
        return Ok(true);
    }
    let old = store
        .source_setting(bitmagnet::ADAPTER, SourceSetting::Egress)
        .map_err(failed("reading the importer's route"))?
        .as_deref()
        .and_then(EgressSetting::decode);
    Ok(match (old, new) {
        (Some(EgressSetting::Socks5(a)), EgressSetting::Socks5(b)) => {
            a.host == b.host && a.port == b.port
        }
        _ => false,
    })
}

/// Writes the route (`None`: removed) and the login's change in one
/// transaction.
fn save(config: &Config, route: Option<&EgressSetting>, login: Change) -> Outcome {
    let store = super::open_exclusive(config)?;
    if let (Some(new), Change::Keep) = (route, &login)
        && !keeps_login(&store, new)?
    {
        return Err(Failure::Refused(LOGIN_FOR_ANOTHER_PROXY.into()));
    }
    let text = route.map(EgressSetting::encode);
    let route = text.as_deref();
    let names = [SOCKS5_USERNAME, SOCKS5_PASSWORD];
    let (mut store, sealed) = match &login {
        Change::Save(l) => {
            let (store, sealed) = seal(store, config, l)?;
            (store, Some(sealed))
        }
        Change::Keep | Change::Remove => (store, None),
    };
    let set: Vec<(&str, &[u8])> = match &sealed {
        Some([u, p]) => vec![(SOCKS5_USERNAME, u), (SOCKS5_PASSWORD, p)],
        None => Vec::new(),
    };
    let remove: &[&str] = match login {
        Change::Remove => &names,
        Change::Keep | Change::Save(_) => &[],
    };
    store
        .set_plugin_egress(bitmagnet::ADAPTER, route, &set, remove)
        .map_err(failed("saving the importer's route"))?;
    match (route, sealed.is_some()) {
        (Some(r), true) => eprintln!("Saved the importer's route ({r}) and its proxy login."),
        (Some(r), false) => eprintln!("Saved the importer's route ({r})."),
        (None, _) => eprintln!("Removed the importer's route and its proxy login."),
    }
    Ok(())
}

/// Seals the login with the install's key file, through the sources'
/// credential path, the store lent to it for the call and handed back.
fn seal(store: Store, config: &Config, login: &Login) -> Outcome<(Store, [Vec<u8>; 2])> {
    let shared = Arc::new(Mutex::new(store));
    let sealed = {
        let creds = SourceCredentials::new(shared.clone(), config.data_dir.clone());
        let one = |name, value| {
            creds
                .seal(bitmagnet::ADAPTER, name, value)
                .map_err(|_| Failure::Failed("sealing the proxy login".into()))
        };
        [
            one(SOCKS5_USERNAME, &login.username)?,
            one(SOCKS5_PASSWORD, &login.password)?,
        ]
    };
    let store = Arc::try_unwrap(shared)
        .map_err(|_| Failure::Failed("sealing the proxy login".into()))?
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    Ok((store, sealed))
}

/// Reads a login file, refusing one that others can read.
pub(super) fn login_from_file(path: &Path) -> Outcome<Login> {
    // Never the path in an error: it may be a password typed in the wrong
    // place.
    let file =
        std::fs::File::open(path).map_err(|_| Failure::Refused(LOGIN_FILE_UNREADABLE.into()))?;
    // Checked on the file opened, so the file read is the file checked.
    let meta = file
        .metadata()
        .map_err(|_| Failure::Refused(LOGIN_FILE_UNREADABLE.into()))?;
    if !(meta.is_file() || is_pipe(&meta)) {
        return Err(Failure::Refused(LOGIN_FILE_KIND.into()));
    }
    open_to_others(&meta)?;
    read_login(file)
}

/// The login from standard input, read from the descriptor (on Windows,
/// the handle) the command was given, so whichever user made the pipe:
/// opening it again by name (`/dev/stdin`) checks this user's right to the
/// other's pipe, and fails once root is dropped. A copy of it is a file of
/// its own, so no buffer it passes through goes unzeroed.
///
/// A terminal is refused, so nothing typed is echoed. One this can't see
/// looks like a pipe nobody has written to (`docker run -i` with nothing
/// piped in), so a wait says what it's waiting for.
fn login_from_stdin() -> Outcome<Login> {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(Failure::Refused(LOGIN_STDIN_TERMINAL.into()));
    }
    let file = same_file(&stdin).map_err(|_| Failure::Refused(LOGIN_STDIN_UNREADABLE.into()))?;
    // Dropped once the login is read, which ends the thread's wait.
    let (_reading, waited) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if waited.recv_timeout(SAY_WAITING_AFTER) == Err(RecvTimeoutError::Timeout) {
            eprintln!("{LOGIN_STDIN_WAITING}");
        }
    });
    read_login(file)
}

#[cfg(unix)]
fn same_file(of: &impl std::os::fd::AsFd) -> std::io::Result<std::fs::File> {
    of.as_fd().try_clone_to_owned().map(Into::into)
}

#[cfg(windows)]
fn same_file(of: &impl std::os::windows::io::AsHandle) -> std::io::Result<std::fs::File> {
    of.as_handle().try_clone_to_owned().map(Into::into)
}

#[cfg(unix)]
fn is_pipe(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_fifo()
}

#[cfg(not(unix))]
fn is_pipe(_: &std::fs::Metadata) -> bool {
    false
}

/// Refuses a login file that other users can read (Unix: any group or
/// other permission bit). On Windows the file's permissions aren't
/// checked; piping the login in (`--login-file -`) keeps it out of files.
#[cfg(unix)]
fn open_to_others(meta: &std::fs::Metadata) -> Outcome {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(Failure::Refused(LOGIN_FILE_OPEN.into()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn open_to_others(_: &std::fs::Metadata) -> Outcome {
    Ok(())
}

/// A user name and a password, one per line: at most 1 KiB read, a line's
/// ending (`\n` or `\r\n`) removed, each line 1 to 255 bytes of UTF-8 and
/// nothing after the password but one line ending. The bytes read are
/// zeroed when done, and no error quotes them.
pub(super) fn read_login(source: impl Read) -> Outcome<Login> {
    // Room for the most read, so the buffer never moves and leaves an
    // unzeroed copy behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_LOGIN_FILE as usize + 1));
    source
        .take(MAX_LOGIN_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Refused("the login can't be read".into()))?;
    if bytes.len() as u64 > MAX_LOGIN_FILE {
        return Err(Failure::Refused(LOGIN_FILE_SHAPE.into()));
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| Failure::Refused(LOGIN_FILE_SHAPE.into()))?;
    // Notepad starts a UTF-8 file with a byte-order mark; it isn't part of
    // the user name.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let (Some(user), Some(pass)) = (lines.next(), lines.next()) else {
        return Err(Failure::Refused(LOGIN_FILE_SHAPE.into()));
    };
    // One line ending after the password is allowed; anything more isn't.
    match (lines.next(), lines.next()) {
        (None, None) | (Some(""), None) => {}
        _ => return Err(Failure::Refused(LOGIN_FILE_SHAPE.into())),
    }
    let login = Login {
        username: Secret::new(user),
        password: Secret::new(pass),
    };
    for (name, value) in [
        (SOCKS5_USERNAME, &login.username),
        (SOCKS5_PASSWORD, &login.password),
    ] {
        consent::check_value(name, value).map_err(|_| Failure::Refused(LOGIN_FILE_SHAPE.into()))?;
    }
    Ok(login)
}

/// Prints the importer's saved route and whether a login is saved.
fn show(config: &Config, json: bool) -> Outcome {
    print!("{}", shown(config, json)?);
    Ok(())
}

/// What `show` prints: the route, and whether a login is saved (`yes`,
/// `no`, or `incomplete` when only half of one is). Never the login.
pub(super) fn shown(config: &Config, json: bool) -> Outcome<String> {
    let db = config.db_path();
    let (route, login) = if db.is_file() {
        // Beside a running server, which shares the store, it reads. Beside
        // a writing import verb, which holds it to itself, it says so, as
        // `status` and `inspect` do.
        let verb = "import egress show";
        let store = Store::open_reader(&db, config.store_config()).map_err(super::read_err(
            &db,
            verb,
            "opening the store",
        ))?;
        let route = store
            .source_setting(bitmagnet::ADAPTER, SourceSetting::Egress)
            .map_err(super::read_err(&db, verb, "reading the importer's route"))?;
        let names = store
            .source_secret_names(bitmagnet::ADAPTER)
            .map_err(super::read_err(
                &db,
                verb,
                "reading the importer's proxy login",
            ))?;
        let has = |n: &str| names.iter().any(|x| x == n);
        let login = match (has(SOCKS5_USERNAME), has(SOCKS5_PASSWORD)) {
            (true, true) => "yes",
            (false, false) => "no",
            _ => "incomplete",
        };
        (route, login)
    } else {
        (None, "no")
    };
    if json {
        return Ok(format!(
            "{}\n",
            json!({ "route": route, "login_saved": login })
        ));
    }
    let mut out = match &route {
        Some(r) => format!("Route: {r}\n"),
        None => "Route: not set (the crawl's network interface if one is set, otherwise \
                 direct)\n"
            .to_string(),
    };
    out.push_str(&format!("Proxy login saved: {login}\n"));
    if login == "incomplete" {
        out.push_str(
            "Only half of the login is saved, so an import through the proxy is refused. Save \
             it again with `lodestar import egress set … --login-file`, or remove it with \
             --no-login.\n",
        );
    }
    Ok(out)
}
