//! An e-mail session without TLS to an address of this computer goes only
//! to a listener Lodestar trusts there (Linux; `loopback::PeerGuard`).
//!
//! The mail server is this test binary, run filtered to [`fake_mail`] with
//! `FAKE_MAIL` set, or a thread of this process. The part with a second
//! account needs `root`, to start one under it; it's skipped otherwise, as
//! that whole test is where the host has no private address of its own. CI
//! runs it as `root` ("mail listener check as root" in `ci.yml`), and fails
//! when it's skipped.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use lodestar_companions::loopback::{self, Account, Approved, Holder, Kin, Listening, PeerGuard};
use lodestar_integrations::net::{ListenerRefusal, NetPolicy, SystemResolver, set_peer_check};
use lodestar_integrations::notify::email::{Email, EmailConfig, SmtpCredentials, SmtpSecurity};
use lodestar_integrations::notify::{
    DeliveryError, Notification, NotificationKind, Notifier, RetryPolicy, deliver,
};
use lodestar_integrations::secret::Secret;

/// `nobody`, on every Linux.
const NOBODY: u32 = 65_534;

/// Serves mail and adds what it's sent to the file at `FAKE_MAIL`: at the
/// address in `FAKE_AT`, saying so in `<FAKE_MAIL>.on`, or on the listener
/// it's given as its input. Never returns when `FAKE_MAIL` is set.
#[test]
fn fake_mail() {
    let Some(got) = std::env::var_os("FAKE_MAIL") else {
        return;
    };
    use std::os::fd::AsFd;
    let got = Path::new(&got);
    let listener = match std::env::var("FAKE_AT") {
        Ok(at) => {
            let l = TcpListener::bind(at).unwrap();
            let on = l.local_addr().unwrap().to_string();
            std::fs::write(got.with_extension("tmp"), on).unwrap();
            std::fs::rename(got.with_extension("tmp"), got.with_extension("on")).unwrap();
            l
        }
        Err(_) => (std::io::stdin().as_fd().try_clone_to_owned().unwrap()).into(),
    };
    serve(listener, got)
}

fn serve(listener: TcpListener, got: &Path) -> ! {
    loop {
        let Ok((conn, _)) = listener.accept() else {
            continue;
        };
        let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
        let mut out = conn.try_clone().unwrap();
        let mut lines = BufReader::new(conn);
        let mut data = false;
        let _ = out.write_all(b"220 mail.test\r\n");
        loop {
            let mut line = String::new();
            if !matches!(lines.read_line(&mut line), Ok(n) if n > 0) {
                break;
            }
            let mut f = std::fs::File::options().append(true).open(got).unwrap();
            f.write_all(line.as_bytes()).unwrap();
            let verb = line.trim_end().to_ascii_uppercase();
            let reply: &[u8] = match verb.as_str() {
                "." if data => {
                    data = false;
                    b"250 queued\r\n"
                }
                _ if data => continue,
                "DATA" => {
                    data = true;
                    b"354 go on\r\n"
                }
                v if v.starts_with("EHLO") => b"250-mail.test\r\n250 AUTH PLAIN LOGIN\r\n",
                v if v.starts_with("AUTH") => b"235 in\r\n",
                _ => b"250 ok\r\n",
            };
            let _ = out.write_all(reply);
        }
    }
}

/// A private address of this computer that isn't loopback.
fn private() -> Option<IpAddr> {
    loopback::host_addresses()?
        .into_iter()
        .find(|ip| matches!(ip, IpAddr::V4(v4) if v4.is_private()))
}

fn mail_to(at: SocketAddr) -> Email {
    let mut c = EmailConfig::new(
        at.ip().to_string(),
        SmtpSecurity::None,
        "lodestar@example.com",
        vec!["me@example.com".into()],
    );
    c.port = at.port();
    c.allow_private = true;
    c.credentials = Some(SmtpCredentials {
        username: Secret::new("user"),
        password: Secret::new("password"),
    });
    Email::new(&c).unwrap()
}

/// The ports said to be under another account, whoever listens there.
static ELSEWHERE: Mutex<Vec<u16>> = Mutex::new(Vec::new());

/// Sets this process's peer check, as `lodestar serve` does, with
/// [`ELSEWHERE`] ahead of what the system says.
fn check() {
    static SET: Once = Once::new();
    SET.call_once(|| {
        let guard = PeerGuard::new(Arc::new(Approved::new())).with_listening(|port| {
            if !ELSEWHERE.lock().unwrap().contains(&port) {
                return loopback::listening(port);
            }
            Some(Listening {
                own: Account::Uid(1000),
                holders: vec![Holder {
                    bound: IpAddr::from([127, 0, 0, 1]),
                    account: Some(Account::Uid(1001)),
                    program: None,
                    kin: Kin::Apart,
                }],
                console: None,
            })
        });
        set_peer_check(Arc::new(guard)).unwrap();
    });
}

/// An e-mail channel as it's built everywhere takes the process's check,
/// with nothing more asked for. It runs everywhere, as any account.
#[tokio::test]
async fn every_email_channel_takes_the_process_check() {
    check();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    ELSEWHERE.lock().unwrap().push(port);
    let mut c = EmailConfig::new(
        "127.0.0.1",
        SmtpSecurity::None,
        "lodestar@example.com",
        vec!["me@example.com".into()],
    );
    c.port = port;
    c.allow_private = true;
    let to_loopback = NetPolicy::download_client();
    let mail = Email::with_policy(&c, to_loopback, Arc::new(SystemResolver)).unwrap();
    let sent = mail
        .attempt(&Notification::new(NotificationKind::Alert, "title", "body"))
        .await;
    assert_eq!(
        sent.map_err(|e| e.error),
        Err(DeliveryError::MailListener(ListenerRefusal::Untrusted))
    );
    let came = server.accept().map(drop).map_err(|e| e.kind());
    assert_eq!(came, Err(std::io::ErrorKind::WouldBlock), "it connected");
}

/// A mail server under `nobody`.
struct Theirs(Child);

impl Theirs {
    fn start(got: &Path, with: impl FnOnce(&mut Command)) -> Theirs {
        // Where `nobody` can run it.
        let exe = got.with_extension("bin");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut cmd = Command::new(&exe);
        cmd.args(["fake_mail", "--exact", "--nocapture", "-q"])
            .env_clear()
            .env("FAKE_MAIL", got)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .uid(NOBODY);
        with(&mut cmd);
        Theirs(cmd.spawn().unwrap())
    }
}

impl Drop for Theirs {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A file any account can add to.
fn shared(dir: &Path, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, PermissionsExt::from_mode(0o777)).unwrap();
    let file = dir.join(name);
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o666)).unwrap();
    file
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The listener's account decides, not the one that serves the connection:
/// a mail server that `root` opened the port for is reached, however it
/// serves, and one under another account is sent nothing.
#[tokio::test]
async fn mail_without_tls_goes_only_to_a_listener_lodestar_trusts() {
    let Some(ip) = private() else {
        eprintln!("skipped: no private address here");
        return;
    };
    check();
    let mail = Notification::new(NotificationKind::Alert, "title", "body");
    let once = RetryPolicy {
        max_attempts: 1,
        ..RetryPolicy::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();

    // One of this account's own.
    let own = TcpListener::bind((ip, 0)).unwrap();
    let (at, got) = (own.local_addr().unwrap(), shared(dir.path(), "own"));
    let file = got.clone();
    std::thread::spawn(move || serve(own, &file));
    assert_eq!(deliver(&mail_to(at), &mail, &once).await.result, Ok(()));
    assert!(read(&got).contains("AUTH PLAIN"));

    if !rustix::process::geteuid().is_root() {
        eprintln!("skipped the rest: it needs root, for a second account");
        return;
    }
    // Opened here, as `root`, and served under another account.
    let opened = TcpListener::bind((ip, 0)).unwrap();
    let at = opened.local_addr().unwrap();
    let got = shared(dir.path(), "served");
    let given = std::os::fd::OwnedFd::from(opened.try_clone().unwrap());
    let _served = Theirs::start(&got, |c| {
        c.stdin(given);
    });
    for _ in 0..5 {
        assert_eq!(deliver(&mail_to(at), &mail, &once).await.result, Ok(()));
    }
    assert_eq!(read(&got).matches("AUTH PLAIN").count(), 5);

    // Opened under the other account.
    let got = shared(dir.path(), "theirs");
    let _theirs = Theirs::start(&got, |c| {
        c.env("FAKE_AT", format!("{ip}:0"));
    });
    wait_for("its address", || got.with_extension("on").exists());
    let at = read(&got.with_extension("on")).parse().unwrap();
    // What "Send test" does, and a notification's delivery.
    let refused = DeliveryError::MailListener(ListenerRefusal::Untrusted);
    let sent = mail_to(at).attempt(&mail).await.map_err(|e| e.error);
    assert_eq!(sent, Err(refused.clone()));
    assert_eq!(
        deliver(&mail_to(at), &mail, &once).await.result,
        Err(refused)
    );
    assert_eq!(read(&got), "", "it was sent something");
}
