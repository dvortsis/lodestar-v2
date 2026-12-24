//! CMP-3: companion credentials and the config files they're written into.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use lodestar_companions::CompanionId;
use lodestar_companions::config_files::{
    ConfigDir, ConfigError, PasswordHash, ReplacedLogin, Username, prowlarr_config, write_prowlarr,
    write_qbittorrent,
};
use lodestar_companions::credentials::{
    CredentialKey, Field, accept_pasted, generate, is_secret_row, open, replace_temporary_password,
    reseal_rows,
};
use lodestar_companions::login_ask::LoginAsk;
use lodestar_integrations::secret::{Secret, SecretError, SecretStore};
use proptest::prelude::*;
use quick_xml::Reader;
use quick_xml::events::Event;

const KEY: &str = "0123456789abcdef0123456789abcdef";
const PASSWORD: &str = "correct-horse-battery-staple-0123456789AB";
const SALT: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// `base64(pbkdf2_hmac('sha512', PASSWORD, SALT, 100000))`, computed
/// independently with Python:
/// `base64.b64encode(hashlib.pbkdf2_hmac('sha512', b'correct-horse-battery-staple-0123456789AB', bytes(range(16)), 100000))`.
const HASH_B64: &str =
    "T5Bv4SU5QnrDJkAskXMzynKx1uD/ik4P907oojzlYs/Tg7l6ZUdYB3IwB3vCgFwJYD/EaP0IwWqe3CrUVpBy0g==";

fn key(id: &str, field: Field) -> CredentialKey {
    CredentialKey::new(CompanionId::parse(id).unwrap(), field)
}

/// The writer's output as plain text, for comparing.
fn qbittorrent_conf(
    existing: Option<&str>,
    username: &Username,
    hash: &PasswordHash,
) -> Result<String, ConfigError> {
    lodestar_companions::config_files::qbittorrent_conf(existing, username, hash)
        .map(|s| s.expose().to_owned())
}

fn fixed_hash() -> &'static PasswordHash {
    static HASH: OnceLock<PasswordHash> = OnceLock::new();
    HASH.get_or_init(|| PasswordHash::with_salt(&Secret::new(PASSWORD), SALT))
}

fn hash_value() -> String {
    format!("\"@ByteArray(AAECAwQFBgcICQoLDA0ODw==:{HASH_B64})\"")
}

/// A fresh folder under the system temp dir, removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new() -> TestDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "lodestar-cmp3-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TestDir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- qBittorrent ----

#[test]
fn qbittorrent_golden_new_file() {
    let out = qbittorrent_conf(None, &Username::default(), fixed_hash()).unwrap();
    assert_eq!(
        out,
        format!(
            "[Preferences]\nWebUI\\Address=127.0.0.1\nWebUI\\AuthSubnetWhitelistEnabled=false\nWebUI\\LocalHostAuth=true\nWebUI\\Password_PBKDF2={}\nWebUI\\Username=lodestar\n",
            hash_value()
        )
    );
}

/// qBittorrent's own documented default (`adminadmin`, as its wiki and
/// shipped configs give it) verifies with our derivation, so qBittorrent
/// accepts what we write.
#[test]
fn qbittorrent_accepts_the_format() {
    // Salt `ARQ77eY1NUZaQsuDHbIMCA==` decoded.
    let salt = [
        0x01, 0x14, 0x3b, 0xed, 0xe6, 0x35, 0x35, 0x46, 0x5a, 0x42, 0xcb, 0x83, 0x1d, 0xb2, 0x0c,
        0x08,
    ];
    let h = PasswordHash::with_salt(&Secret::new("adminadmin"), salt);
    assert_eq!(
        h.to_qbittorrent(),
        "@ByteArray(ARQ77eY1NUZaQsuDHbIMCA==:0WMRkYTUWVT9wVvdDtHAjU9b3b7uB8NR1Gur2hmQCvCDpm39Q+PsJRJPaCU51dEiz+dTzh8qbPsL8WkFljQYFQ==)"
    );
    assert_eq!(
        fixed_hash().to_qbittorrent(),
        format!("@ByteArray(AAECAwQFBgcICQoLDA0ODw==:{HASH_B64})")
    );
}

#[test]
fn qbittorrent_updates_only_its_keys() {
    let existing = "[Application]\nFileLogger\\Enabled=true\n\n[BitTorrent]\nSession\\Port=6881\n\n[Preferences]\nGeneral\\Locale=en\nWebUI\\Address=*\nWebUI\\Port=8080\n; a comment\n\n[LegalNotice]\nAccepted=true\n";
    let out = qbittorrent_conf(Some(existing), &Username::default(), fixed_hash()).unwrap();
    assert_eq!(
        out,
        format!(
            "[Application]\nFileLogger\\Enabled=true\n\n[BitTorrent]\nSession\\Port=6881\n\n[Preferences]\nGeneral\\Locale=en\nWebUI\\Address=127.0.0.1\nWebUI\\Port=8080\nWebUI\\AuthSubnetWhitelistEnabled=false\nWebUI\\LocalHostAuth=true\nWebUI\\Password_PBKDF2={}\nWebUI\\Username=lodestar\n; a comment\n\n[LegalNotice]\nAccepted=true\n",
            hash_value()
        )
    );
    // Running it again changes nothing.
    assert_eq!(
        qbittorrent_conf(Some(&out), &Username::default(), fixed_hash()).unwrap(),
        out
    );
}

#[test]
fn qbittorrent_finds_its_keys_however_qt_spells_them() {
    // Root keys with the section as a prefix, `/` separators, a
    // `[Preferences\WebUI]` group, a duplicate and CRLF line ends.
    let existing = "[General]\r\nPreferences/WebUI/Address=0.0.0.0\r\n[Preferences\\WebUI]\r\nUsername=admin\r\n[Preferences]\r\nWebUI\\Username=other\r\nWebUI\\Password_PBKDF2=\"@ByteArray(old)\"\r\n";
    let out = qbittorrent_conf(Some(existing), &Username::default(), fixed_hash()).unwrap();
    assert_eq!(
        out,
        format!(
            "[General]\r\nPreferences/WebUI/Address=127.0.0.1\r\n[Preferences\\WebUI]\r\nUsername=lodestar\r\n[Preferences]\r\nWebUI\\Password_PBKDF2={}\r\nWebUI\\AuthSubnetWhitelistEnabled=false\r\nWebUI\\LocalHostAuth=true\r\n",
            hash_value()
        )
    );
}

#[test]
fn an_escaped_trailing_backslash_is_not_a_continuation() {
    let existing = "[BitTorrent]\nSession\\DefaultSavePath=C:\\\\Downloads\\\\\n; ends in one \\\n";
    let out = qbittorrent_conf(Some(existing), &Username::default(), fixed_hash()).unwrap();
    assert!(out.starts_with(existing), "{out}");
}

#[test]
fn qbittorrent_adds_a_section_to_a_file_without_one() {
    let out = qbittorrent_conf(
        Some("[BitTorrent]\nSession\\Port=6881"),
        &Username::parse("me").unwrap(),
        fixed_hash(),
    )
    .unwrap();
    assert_eq!(
        out,
        format!(
            "[BitTorrent]\nSession\\Port=6881\n\n[Preferences]\nWebUI\\Address=127.0.0.1\nWebUI\\AuthSubnetWhitelistEnabled=false\nWebUI\\LocalHostAuth=true\nWebUI\\Password_PBKDF2={}\nWebUI\\Username=me\n",
            hash_value()
        )
    );
}

#[test]
fn qbittorrent_refuses_malformed_files() {
    for (bad, line) in [
        (
            "[Preferences]\nWebUI\\Port=8080\\\nWebUI\\Address=*\n",
            Some(2),
        ),
        (
            "[Preferences]\nWebUI\\Port=8080\rWebUI\\Address=*\n",
            Some(2),
        ),
        ("[Preferences\nWebUI\\Address=*\n", Some(1)),
        ("[Preferences]\nWebUI%5CAddress=*\n", Some(2)),
        ("[Pref%65rences]\nWebUI\\Address=*\n", Some(1)),
        ("[Preferences]\nWebUI\\Address=*\0\n", None),
        // Qt is case-sensitive on Unix: these aren't qBittorrent's keys.
        ("[Preferences]\nwebui\\address=*\n", Some(2)),
        ("[preferences]\nFoo=1\n", Some(1)),
        ("[General]\npreferences/WebUI/Address=*\n", Some(2)),
        // Qt trims `\v` from a section name and doesn't skip `\f` before
        // `[`; Rust's ASCII whitespace is the other way round.
        (
            "[Preferences]\nA=1\n[\x0BPreferences]\nWebUI\\Address=0.0.0.0\n",
            Some(3),
        ),
        ("[Preferences]\n\x0C[X]\nWebUI\\Address=0.0.0.0\n", Some(2)),
        ("[Preferences]\nWebUI\\Locale=a\x7fb\n", Some(2)),
        // Qt cuts a line at an unquoted `;`, and names `[]` `/`.
        (
            "[Preferences]\nA=1\n[Preferences ; old]\nWebUI\\Address=*\n",
            Some(3),
        ),
        ("[Preferences;x]\nWebUI\\Address=*\n", Some(1)),
        ("[Preferences\\WebUI;]\nAddress=*\n", Some(1)),
        ("[]\nPreferences\\WebUI\\Address=*\n", Some(1)),
        ("[ ]\nPreferences\\WebUI\\Address=*\n", Some(1)),
        ("[\"Preferences\"]\nWebUI\\Address=*\n", Some(1)),
        ("[Preferences]x\nWebUI\\Address=*\n", Some(1)),
        ("[Preferences]\nWebUI\\Address;x=*\n", Some(2)),
        ("[Preferences]\nWebUI\\Port=1\nWebUI%5CAddress=*\n", Some(3)),
        // Qt decodes `%2F` to `/`.
        ("[Preferences]\nWebUI%2FAddress=*\n", Some(2)),
        // A quoted value running on hides the lines inside it.
        (
            "[Preferences]\nWebUI\\Locale=\"x\nWebUI\\Address=0.0.0.0\n\"\n",
            Some(2),
        ),
    ] {
        match qbittorrent_conf(Some(bad), &Username::default(), fixed_hash()) {
            Err(ConfigError::Malformed { line: l, .. }) => assert_eq!(l, line, "{bad:?}"),
            other => panic!("{bad:?}: {other:?}"),
        }
    }
}

#[test]
fn usernames_are_checked() {
    for bad in ["", "a b", "a\nb", "[x]", "a=b", "ä", &"x".repeat(65)] {
        assert!(Username::parse(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        Username::parse("Admin_1.x-y").unwrap().as_str(),
        "Admin_1.x-y"
    );
}

// ---- Prowlarr ----

/// Every element Lodestar writes.
const PROWLARR_OURS: [&str; 6] = [
    "BindAddress",
    "ApiKey",
    "AuthenticationMethod",
    "AuthenticationRequired",
    "AuthenticationEnabled",
    "AllowedHosts",
];

/// The login part of what's written.
const LOGIN: &str = "<AuthenticationMethod>Forms</AuthenticationMethod>\n  <AuthenticationRequired>Enabled</AuthenticationRequired>\n  <AuthenticationEnabled>False</AuthenticationEnabled>\n  <AllowedHosts></AllowedHosts>";

const PROWLARR_EXISTING: &str = "<Config>\n  <BindAddress>*</BindAddress>\n  <Port>9696</Port>\n  <SslPort>6969</SslPort>\n  <EnableSsl>False</EnableSsl>\n  <LaunchBrowser>True</LaunchBrowser>\n  <ApiKey>ffffffffffffffffffffffffffffffff</ApiKey>\n  <AuthenticationMethod>None</AuthenticationMethod>\n  <Branch>master</Branch>\n  <UrlBase></UrlBase>\n  <InstanceName>Prowl &amp; co</InstanceName>\n  <!-- kept -->\n</Config>";

#[test]
fn prowlarr_golden_new_file() {
    let (out, open) = prowlarr_config(None, &Secret::new(KEY), LoginAsk::Always).unwrap();
    assert_eq!(
        out.expose(),
        format!(
            "<Config>\n  <BindAddress>127.0.0.1</BindAddress>\n  <ApiKey>{KEY}</ApiKey>\n  {LOGIN}\n</Config>\n"
        )
    );
    assert_eq!(open, None, "nothing was changed");
}

#[test]
fn prowlarr_updates_only_its_keys() {
    let (out, open) =
        prowlarr_config(Some(PROWLARR_EXISTING), &Secret::new(KEY), LoginAsk::Always).unwrap();
    let rest = LOGIN.split_once("\n").unwrap().1;
    let want = PROWLARR_EXISTING
        .replace("<BindAddress>*", "<BindAddress>127.0.0.1")
        .replace("ffffffffffffffffffffffffffffffff", KEY)
        .replace(">None<", ">Forms<")
        .replace("\n</Config>", &format!("\n{rest}\n</Config>"));
    assert_eq!(out.expose(), want);
    assert_eq!(open, Some(ReplacedLogin::None));
    let (again, open) =
        prowlarr_config(Some(out.expose()), &Secret::new(KEY), LoginAsk::Always).unwrap();
    assert_eq!(again.expose(), want);
    assert_eq!(open, None);
}

#[test]
fn prowlarr_adds_missing_keys_and_drops_duplicates() {
    let (out, _) = prowlarr_config(
        Some("<?xml version=\"1.0\"?>\n<Config>\n  <Port>9696</Port>\n  <ApiKey/>\n  <ApiKey>old</ApiKey>\n</Config>\n"),
        &Secret::new(KEY), LoginAsk::Always)
    .unwrap();
    assert_eq!(
        out.expose(),
        format!(
            "<?xml version=\"1.0\"?>\n<Config>\n  <Port>9696</Port>\n  <ApiKey>{KEY}</ApiKey>\n  \n  <BindAddress>127.0.0.1</BindAddress>\n  {LOGIN}\n</Config>\n"
        )
    );
    let (out, _) = prowlarr_config(Some("<Config/>"), &Secret::new(KEY), LoginAsk::Always).unwrap();
    assert_eq!(
        out.expose(),
        format!(
            "<Config>\n  <BindAddress>127.0.0.1</BindAddress>\n  <ApiKey>{KEY}</ApiKey>\n  {LOGIN}\n</Config>"
        )
    );
}

/// Asking fewer people, the file names the hosts Prowlarr answers for, in
/// the same write: it reads that list only as it starts.
#[test]
fn prowlarrs_hosts_go_with_the_login_setting() {
    let hosts = |file: &str, ask| {
        let (out, _) = prowlarr_config(Some(file), &Secret::new(KEY), ask).unwrap();
        let text = out.expose();
        assert_eq!(text.matches("<AllowedHosts>").count(), 1, "{file}");
        let (_, rest) = text.split_once("<AllowedHosts>").unwrap();
        rest.split_once("</AllowedHosts>").unwrap().0.to_owned()
    };
    let with = |v: &str| format!("<Config><AllowedHosts>{v}</AllowedHosts></Config>");
    let own = "127.0.0.1,localhost";
    // An address that means "every address" is no host to Prowlarr.
    let every = [with("0.0.0.0"), with("[::]"), with(" ::;0.0.0.0,")];
    for none in (["<Config/>".to_owned(), with(""), with(" , ;")].into_iter()).chain(every) {
        assert_eq!(hosts(&none, LoginAsk::NotLocal), own, "{none}");
    }
    assert_eq!(hosts("<Config/>", LoginAsk::Always), "");
    // Lodestar's own goes with the choice; yours stays, as you wrote it.
    assert_eq!(hosts(&with(own), LoginAsk::NotLocal), own);
    assert_eq!(hosts(&with(own), LoginAsk::Always), "");
    for ask in [LoginAsk::Always, LoginAsk::NotLocal] {
        for yours in ["My.lan;nas", "0.0.0.0,nas"] {
            assert_eq!(hosts(&with(yours), ask), yours);
        }
    }
}

/// Whatever login settings a file has, what's written asks everyone for a
/// login, and the setting it replaced is named, read as Prowlarr reads it.
#[test]
fn prowlarr_always_asks_for_a_login() {
    let m = |v: &str| format!("<AuthenticationMethod>{v}</AuthenticationMethod>");
    let req = |v: &str| format!("<AuthenticationRequired>{v}</AuthenticationRequired>");
    let on = "<AuthenticationEnabled>True</AuthenticationEnabled>";
    let (none, external, local) = (
        Some(ReplacedLogin::None),
        Some(ReplacedLogin::External),
        Some(ReplacedLogin::Local),
    );
    for (was, open, basic) in [
        (String::new(), none, false),
        (m("None"), none, false),
        (m("none"), none, false),
        (m("0"), none, false),
        (m("Other"), none, false),
        (m("Forms") + &m("Forms"), none, false),
        (m("External"), external, false),
        (m(" external "), external, false),
        (m("3"), external, false),
        (m("<![CDATA[External]]>"), external, false),
        (m("<![CDATA[Basic]]>"), None, true),
        (m("Forms"), None, false),
        (m("Forms") + &req("Enabled"), None, false),
        (m("Forms") + &req("DisabledForLocalAddresses"), local, false),
        (m("2") + &req("1"), local, false),
        (m("Basic") + &req("disabledforlocaladdresses"), local, true),
        (m("Basic"), None, true),
        (m("None") + on, None, true),
    ] {
        let file = format!("<Config>{was}</Config>");
        let (out, told) =
            prowlarr_config(Some(&file), &Secret::new(KEY), LoginAsk::Always).unwrap();
        assert_eq!(told, open, "{was}");
        // Chosen for local addresses, that alone isn't a setting replaced.
        let (local, told) =
            prowlarr_config(Some(&file), &Secret::new(KEY), LoginAsk::NotLocal).unwrap();
        assert_eq!(told, open.filter(|o| *o != ReplacedLogin::Local), "{was}");
        let required = "<AuthenticationRequired>";
        let to_local = out.expose().replace(
            &format!("{required}Enabled"),
            &format!("{required}DisabledForLocalAddresses"),
        );
        let hosts = "<AllowedHosts>";
        let to_local = to_local.replace(
            &format!("{hosts}<"),
            &format!("{hosts}127.0.0.1,localhost<"),
        );
        assert_eq!(local.expose(), to_local, "nothing else differs");
        let got = xml_descendants(out.expose());
        for (k, v) in [
            (
                "AuthenticationMethod",
                if basic { "Basic" } else { "Forms" },
            ),
            ("AuthenticationRequired", "Enabled"),
            ("AuthenticationEnabled", "False"),
        ] {
            let all: Vec<_> = got.iter().filter(|(n, _)| n == k).map(|(_, v)| v).collect();
            assert_eq!(all, [v], "{was}: {k}");
        }
    }
}

#[test]
fn prowlarr_refuses_malformed_files_and_bad_keys() {
    for bad in [
        "",
        "<Other></Other>",
        "<Config></Config><Config></Config>",
        "<Config><Port>1</Port>",
        "<Config><ApiKey><x/></ApiKey></Config>",
        "<Config></Port></Config>",
        "junk<Config></Config>",
        "<!DOCTYPE Config [<!ENTITY x \"y\">]><Config></Config>",
        "<Config><!-- a -- b --></Config>",
        // Prowlarr reads `Descendants(key)` and resets a key it finds twice.
        "<Config><X><BindAddress>*</BindAddress></X></Config>",
        "<Config><X><ApiKey/></X></Config>",
        "<Config><Config/></Config>",
        "<Config xmlns=\"urn:x\"></Config>",
    ] {
        assert!(
            matches!(
                prowlarr_config(Some(bad), &Secret::new(KEY), LoginAsk::Always),
                Err(ConfigError::Malformed { .. })
            ),
            "{bad:?}"
        );
    }
    for bad in [
        "short",
        "0123456789abcdef0123456789abcde<",
        "</ApiKey><x>0123456789abcdef0123",
    ] {
        assert!(matches!(
            prowlarr_config(None, &Secret::new(bad), LoginAsk::Always),
            Err(ConfigError::Rejected(_))
        ));
    }
}

// ---- Files ----

fn opened(dir: &TestDir) -> ConfigDir {
    ConfigDir::open(dir.path(), &[]).unwrap()
}

#[test]
fn files_are_written_atomically_and_privately() {
    let dir = TestDir::new();
    let qbit = dir.path().join("qBittorrent.conf");
    std::fs::write(&qbit, "[BitTorrent]\nSession\\Port=6881\n").unwrap();
    let d = opened(&dir);
    write_qbittorrent(
        &d,
        "qBittorrent.conf",
        &Username::default(),
        &Secret::new(PASSWORD),
    )
    .unwrap();
    let text = std::fs::read_to_string(&qbit).unwrap();
    assert!(text.starts_with("[BitTorrent]\nSession\\Port=6881\n\n[Preferences]\n"));
    assert!(text.contains("WebUI\\Password_PBKDF2=\"@ByteArray("));
    assert!(!text.contains(PASSWORD));

    let prowlarr = dir.path().join("config.xml");
    write_prowlarr(
        &d,
        "config.xml",
        &Secret::new(KEY),
        LoginAsk::Always,
        |_| Ok(()),
    )
    .unwrap();
    assert!(std::fs::read_to_string(&prowlarr).unwrap().contains(KEY));

    // No temporary file is left behind.
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["config.xml", "qBittorrent.conf"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&qbit, &prowlarr] {
            let mode = std::fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{p:?}");
        }
    }
}

/// qBittorrent loads `qBittorrent_new.conf` first and renames it over the
/// config, so a leftover one would undo our write: refused, both left as
/// they were.
#[test]
fn a_leftover_qbittorrent_new_conf_is_refused() {
    let dir = TestDir::new();
    let conf = dir.path().join("qBittorrent.conf");
    let pending = dir.path().join("qBittorrent_new.conf");
    std::fs::write(&conf, "[Preferences]\nWebUI\\Address=*\n").unwrap();
    std::fs::write(&pending, "[Preferences]\nWebUI\\Address=*\n").unwrap();
    let d = opened(&dir);
    let write = || {
        write_qbittorrent(
            &d,
            "qBittorrent.conf",
            &Username::default(),
            &Secret::new(PASSWORD),
        )
    };
    assert_eq!(write(), Err(ConfigError::PendingRewrite));
    for p in [&conf, &pending] {
        assert_eq!(
            std::fs::read_to_string(p).unwrap(),
            "[Preferences]\nWebUI\\Address=*\n"
        );
    }
    std::fs::remove_file(&pending).unwrap();
    write().unwrap();
}

#[test]
fn a_bad_existing_file_is_left_alone() {
    let dir = TestDir::new();
    let p = dir.path().join("config.xml");
    let d = opened(&dir);
    let write =
        |name: &str| write_prowlarr(&d, name, &Secret::new(KEY), LoginAsk::Always, |_| Ok(()));
    std::fs::write(&p, "<Config><Port>1</Port>").unwrap();
    assert!(matches!(
        write("config.xml"),
        Err(ConfigError::Malformed { .. })
    ));
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "<Config><Port>1</Port>"
    );

    std::fs::write(&p, vec![b'<'; (1 << 20) + 1]).unwrap();
    assert_eq!(write("config.xml"), Err(ConfigError::TooLarge));
    std::fs::write(&p, [0xff, 0xfe]).unwrap();
    assert!(matches!(
        write("config.xml"),
        Err(ConfigError::Malformed { .. })
    ));

    std::fs::create_dir(dir.path().join("folder")).unwrap();
    assert_eq!(write("folder"), Err(ConfigError::NotAFile));
    // A file name is one plain name.
    for bad in ["", ".", "..", "nope/config.xml"] {
        assert_eq!(write(bad), Err(ConfigError::NotAFile), "{bad:?}");
    }
    assert!(!dir.path().join("nope").exists());
}

#[cfg(unix)]
#[test]
fn a_symlink_is_refused() {
    let dir = TestDir::new();
    let target = dir.path().join("elsewhere.xml");
    std::fs::write(&target, "<Config></Config>").unwrap();
    let link = dir.path().join("config.xml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let d = opened(&dir);
    assert_eq!(
        write_prowlarr(
            &d,
            "config.xml",
            &Secret::new(KEY),
            LoginAsk::Always,
            |_| Ok(())
        ),
        Err(ConfigError::NotAFile)
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "<Config></Config>"
    );
    // A link to nowhere is refused as well, and nothing is made there.
    let gone = dir.path().join("gone.xml");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&gone, &link).unwrap();
    assert_eq!(
        write_prowlarr(
            &d,
            "config.xml",
            &Secret::new(KEY),
            LoginAsk::Always,
            |_| Ok(())
        ),
        Err(ConfigError::NotAFile)
    );
    assert!(!gone.exists());
}

/// The folders below the data folder are made when missing, and a link or
/// a file at any of them is refused without anything written through it.
#[cfg(unix)]
#[test]
fn a_link_at_any_folder_is_refused() {
    let below = ["companions", "qbittorrent", "home", "qBittorrent", "config"];
    for at in 0..below.len() {
        let root = TestDir::new();
        let elsewhere = TestDir::new();
        let mut path = root.path().to_path_buf();
        for name in &below[..at] {
            path.push(name);
            std::fs::create_dir(&path).unwrap();
        }
        std::os::unix::fs::symlink(elsewhere.path(), path.join(below[at])).unwrap();
        assert_eq!(
            ConfigDir::open(root.path(), &below).err(),
            Some(ConfigError::FolderLink),
            "a link at {at}"
        );
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);

        // A file in its place is refused too.
        std::fs::remove_file(path.join(below[at])).unwrap();
        std::fs::write(path.join(below[at]), "").unwrap();
        assert_eq!(
            ConfigDir::open(root.path(), &below).err(),
            Some(ConfigError::FolderLink),
            "a file at {at}"
        );
    }
    // Names that aren't one plain name are refused, and nothing is made.
    let root = TestDir::new();
    for bad in ["", ".", "..", "a/b"] {
        assert_eq!(
            ConfigDir::open(root.path(), &["companions", bad]).err(),
            Some(ConfigError::FolderLink),
            "{bad:?}"
        );
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    // All missing: made, private, and the write lands at the end.
    let d = ConfigDir::open(root.path(), &below).unwrap();
    write_prowlarr(
        &d,
        "config.xml",
        &Secret::new(KEY),
        LoginAsk::Always,
        |_| Ok(()),
    )
    .unwrap();
    let mut end = root.path().to_path_buf();
    end.extend(below);
    assert!(end.join("config.xml").is_file());
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&end).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

/// The data folder itself may be a link (the operator's choice).
#[cfg(unix)]
#[test]
fn the_data_folder_itself_may_be_a_link() {
    let real = TestDir::new();
    let holder = TestDir::new();
    let data = holder.path().join("data");
    std::os::unix::fs::symlink(real.path(), &data).unwrap();
    let d = ConfigDir::open(&data, &["companions", "prowlarr", "home"]).unwrap();
    write_prowlarr(
        &d,
        "config.xml",
        &Secret::new(KEY),
        LoginAsk::Always,
        |_| Ok(()),
    )
    .unwrap();
    assert!(
        real.path()
            .join("companions/prowlarr/home/config.xml")
            .is_file()
    );
}

/// A write lands in the folder that was opened.
#[cfg(unix)]
#[test]
fn a_write_lands_in_the_folder_that_was_opened() {
    let root = TestDir::new();
    let elsewhere = TestDir::new();
    let below = ["companions", "qbittorrent", "home", "qBittorrent", "config"];
    for at in 0..below.len() {
        let d = ConfigDir::open(root.path(), &below).unwrap();
        let mut path = root.path().to_path_buf();
        path.extend(&below[..=at]);
        let aside = path.with_extension("aside");
        std::fs::rename(&path, &aside).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &path).unwrap();

        write_qbittorrent(
            &d,
            "qBittorrent.conf",
            &Username::default(),
            &Secret::new(PASSWORD),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_dir(elsewhere.path()).unwrap().count(),
            0,
            "moved aside at {at}"
        );
        let mut landed = aside.clone();
        landed.extend(&below[at + 1..]);
        assert!(
            landed.join("qBittorrent.conf").is_file(),
            "moved aside at {at}"
        );

        // Put it back for the next round.
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
    }
}

// ---- Sealing and rotation ----

#[test]
fn rotation_reseals_companion_rows_and_they_still_open() {
    let dir = TestDir::new();
    let mut store = SecretStore::open_or_create(dir.path()).unwrap();
    let qbit = key("qbittorrent", Field::WebUiPassword);
    let prowlarr = key("prowlarr", Field::ApiKey);
    let a = generate(&store, &qbit).unwrap();
    let b = generate(&store, &prowlarr).unwrap();
    let other = store.seal("source:x", &Secret::new("x")).unwrap();
    let rows = [
        (a.row.key.clone(), a.row.value.clone()),
        (b.row.key.clone(), b.row.value.clone()),
        ("sources.secret.x/api_key".to_owned(), other),
    ];
    let view = || rows.iter().map(|(k, v)| (k.as_str(), v));

    // Nothing to do before a rotation.
    assert!(reseal_rows(&store, view()).unwrap().is_empty());

    store.rotate().unwrap();
    let resealed = reseal_rows(&store, view()).unwrap();
    assert_eq!(
        resealed.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        [qbit.row_key(), prowlarr.row_key()]
    );
    store.retire_old_keys().unwrap();
    let store = SecretStore::open_or_create(dir.path()).unwrap();
    for (k, issued, row) in [(&qbit, &a, &resealed[0]), (&prowlarr, &b, &resealed[1])] {
        assert_eq!(
            open(&store, k, &row.value).unwrap().expose(),
            issued.secret.expose()
        );
        // The old row no longer opens: without the reseal it'd be lost.
        assert!(matches!(
            open(&store, k, &issued.row.value),
            Err(lodestar_companions::credentials::CredentialError::Sealed(
                SecretError::UnknownKey(_)
            ))
        ));
    }
}

#[test]
fn a_credential_opens_only_as_its_own_field() {
    let store = SecretStore::from_key(&[1; 32]);
    let pw = key("qbittorrent", Field::WebUiPassword);
    let issued = generate(&store, &pw).unwrap();
    assert!(matches!(
        open(
            &store,
            &key("qbittorrent", Field::ApiKey),
            &issued.row.value
        ),
        Err(lodestar_companions::credentials::CredentialError::Sealed(
            SecretError::Open
        ))
    ));
    assert!(open(&store, &pw, &issued.row.value).is_ok());
}

#[test]
fn a_malformed_companion_secret_row_stops_the_reseal() {
    let store = SecretStore::from_key(&[1; 32]);
    let sealed = store.seal("x", &Secret::new("x")).unwrap();
    assert!(is_secret_row("companions.BAD.secret.x"));
    assert!(reseal_rows(&store, [("companions.BAD.secret.x", &sealed)]).is_err());
}

// ---- Never logged ----

struct Capture(Mutex<Vec<String>>);

impl lodestar_log::Sink for Capture {
    fn record(&self, record: &lodestar_log::Record<'_>) {
        self.0.lock().unwrap().push(format!(
            "{record:?} {}",
            record.text(lodestar_log::Mask::NONE, None)
        ));
    }
}

#[test]
fn no_plaintext_reaches_logs_or_debug_output() {
    static SINK: OnceLock<Capture> = OnceLock::new();
    let sink = SINK.get_or_init(|| Capture(Mutex::new(Vec::new())));
    assert!(
        lodestar_log::set_sink(sink).is_ok(),
        "a sink was already set"
    );
    // Every event these crates declare, Debug and opt-in ones included.
    for c in [
        &lodestar_companions::log_events::CATALOGUE,
        &lodestar_integrations::log_events::CATALOGUE,
    ] {
        for e in c.events {
            e.set_on(true);
        }
    }

    let dir = TestDir::new();
    let store = SecretStore::from_key(&[3; 32]);
    let qbit = key("qbittorrent", Field::WebUiPassword);
    let prowlarr = key("prowlarr", Field::ApiKey);
    let mut plaintext = Vec::new();
    let mut shown = Vec::new();

    let a = generate(&store, &qbit).unwrap();
    let b = generate(&store, &prowlarr).unwrap();
    let pasted = accept_pasted(&store, &qbit, Secret::new("Tmp4Pass9x")).unwrap();
    let change = replace_temporary_password(&store, &qbit, &pasted.value).unwrap();
    let again = generate(&store, &prowlarr).unwrap();
    let refused = accept_pasted(&store, &prowlarr, Secret::new("REFUSED-SECRET-VALUE"));
    let hash = PasswordHash::new(&a.secret).unwrap();
    let qpath = dir.path().join("qBittorrent.conf");
    let d = opened(&dir);
    write_qbittorrent(
        &d,
        "qBittorrent.conf",
        &Username::default(),
        &change.next.secret,
    )
    .unwrap();
    write_prowlarr(
        &d,
        "config.xml",
        &again.secret,
        LoginAsk::Always,
        |_| Ok(()),
    )
    .unwrap();
    let bad_xml = prowlarr_config(
        Some(&format!(
            "<Config><ApiKey>{}</ApiKey>",
            again.secret.expose()
        )),
        &b.secret,
        LoginAsk::Always,
    );

    for s in [
        &a.secret,
        &b.secret,
        &change.temporary,
        &change.next.secret,
        &again.secret,
    ] {
        plaintext.push(s.expose().to_owned());
    }
    plaintext.push("REFUSED-SECRET-VALUE".to_owned());
    shown.push(format!(
        "{a:?} {b:?} {pasted:?} {change:?} {again:?} {hash:?}"
    ));
    shown.push(format!("{refused:?} {}", refused.as_ref().unwrap_err()));
    shown.push(format!("{bad_xml:?} {}", bad_xml.as_ref().unwrap_err()));
    shown.push(std::fs::read_to_string(&qpath).unwrap());
    shown.extend(sink.0.lock().unwrap().iter().cloned());

    for p in &plaintext {
        for s in &shown {
            assert!(!s.contains(p.as_str()), "plaintext found in {s:?}");
        }
    }
}

// ---- Property tests ----

/// The `(logical key, value)` entries of a Qt INI text, in order, read
/// as Qt does on Unix: case-sensitive, `;` comments, `[General]` (any
/// case, trimmed) the root. Panics on a quote left open at a line end,
/// which Qt would carry onto the next line.
fn ini_entries(text: &str) -> Vec<(String, String)> {
    let mut section = String::new();
    let mut out = Vec::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let trim = |s: &str| s.trim_matches(|c: char| c.is_ascii_whitespace()).to_owned();
    for line in text.lines() {
        // Qt reads `\` and the next character as a pair, and ends the line
        // at the first `;` outside quotes.
        let (mut quoted, mut escaped, mut cut) = (false, false, line.len());
        for (i, c) in line.char_indices() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            } else if c == ';' && !quoted {
                cut = i;
                break;
            }
        }
        assert!(!quoted || cut < line.len(), "open quote in {line:?}");
        let t = trim(&line[..cut]);
        if let Some(rest) = t.strip_prefix('[') {
            let name = trim(rest.split_once(']').unwrap().0);
            // `[]` is the group `/`, not the root.
            section = if name.is_empty() {
                "/\\".to_owned()
            } else if name.eq_ignore_ascii_case("general") {
                String::new()
            } else {
                format!("{}\\", name.replace('/', "\\"))
            };
        } else if let Some((k, v)) = t.split_once('=') {
            let k = trim(k).replace('/', "\\");
            out.push((format!("{section}{k}"), v.to_owned()));
        }
    }
    out
}

const OURS: [&str; 5] = [
    "Preferences\\WebUI\\Address",
    "Preferences\\WebUI\\AuthSubnetWhitelistEnabled",
    "Preferences\\WebUI\\LocalHostAuth",
    "Preferences\\WebUI\\Password_PBKDF2",
    "Preferences\\WebUI\\Username",
];

/// Our keys exactly once each, with no variant differing only in case.
fn assert_ours_once(entries: &[(String, String)], out: &str) {
    for k in OURS {
        assert_eq!(entries.iter().filter(|(e, _)| e == k).count(), 1, "{out:?}");
        assert!(
            !entries
                .iter()
                .any(|(e, _)| e != k && e.eq_ignore_ascii_case(k)),
            "{out:?}"
        );
    }
}

fn ini_line() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        "; [a-zA-Z0-9 =]{0,12}".prop_map(|s| s),
        "\\[ ?(Preferences|preferences|BitTorrent|General|general|) ?(; ?x)?\\]".prop_map(|s| s),
        Just("Preferences\\WebUI\\Address=*".to_owned()),
        "WebUI\\\\(LocalHostAuth|AuthSubnetWhitelistEnabled)=(true|false)".prop_map(|s| s),
        "(Session\\\\Port|Accepted|Preferences/WebUI/Address)=[a-zA-Z0-9*.\" ]{0,8}".prop_map(|s| s),
        "(WebUI|webui)\\\\(Address|address|Port|Username|Password_PBKDF2|Locale)=[a-zA-Z0-9*.,\" ]{0,12}"
            .prop_map(|s| s),
    ]
}

/// A mini Prowlarr config: child elements with simple text, some nested
/// one level down.
fn xml_children() -> impl Strategy<Value = Vec<(bool, String, String)>> {
    prop::collection::vec(
        (
            prop::bool::weighted(0.1),
            "(Port|ApiKey|BindAddress|AuthenticationMethod|AuthenticationRequired|AuthenticationEnabled|Branch|LogLevel|UrlBase)",
            "[a-zA-Z0-9 *.]{0,10}",
        ),
        0..8,
    )
}

/// Every element below the root, at any depth, with its text: what
/// Prowlarr's `Descendants(key)` sees.
fn xml_descendants(text: &str) -> Vec<(String, String)> {
    let mut r = Reader::from_str(text);
    let mut out = Vec::new();
    let mut depth = 0;
    loop {
        match r.read_event().unwrap() {
            Event::Start(e) => {
                depth += 1;
                if depth >= 2 {
                    out.push((e.name().into_inner().to_owned(), String::new()));
                }
            }
            Event::Empty(e) if depth >= 1 => {
                out.push((e.name().into_inner().to_owned(), String::new()));
            }
            Event::Text(t) if depth >= 2 => {
                out.last_mut().unwrap().1 = t.xml10_content().into_owned();
            }
            Event::End(_) => depth -= 1,
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn assert_prowlarr_keys_once(text: &str) {
    let got = xml_descendants(text);
    for (name, value) in [("BindAddress", "127.0.0.1"), ("ApiKey", KEY)] {
        let found: Vec<_> = got.iter().filter(|(n, _)| n == name).collect();
        assert_eq!(found.len(), 1, "{text}");
        assert_eq!(found[0].1, value);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn qbittorrent_output_parses_with_our_keys_once(lines in prop::collection::vec(ini_line(), 0..20)) {
        let existing = lines.join("\n");
        let out = match qbittorrent_conf(Some(&existing), &Username::default(), fixed_hash()) {
            Ok(out) => out,
            Err(ConfigError::Malformed { .. }) => return Ok(()),
            Err(e) => panic!("{e:?}"),
        };
        let entries = ini_entries(&out);
        assert_ours_once(&entries, &out);
        let want = [
            "127.0.0.1".to_owned(),
            "false".to_owned(),
            "true".to_owned(),
            hash_value(),
            "lodestar".to_owned(),
        ];
        for (k, v) in OURS.iter().zip(&want) {
            let found: Vec<_> = entries.iter().filter(|(e, _)| e == k).collect();
            prop_assert_eq!(found.len(), 1, "{}", out);
            prop_assert_eq!(&found[0].1, v);
        }
        // Everything else is unchanged and in order.
        let others = |text: &str| ini_entries(text).into_iter().filter(|(k, _)| !OURS.contains(&k.as_str())).collect::<Vec<_>>();
        prop_assert_eq!(others(&out), others(&existing));
    }

    #[test]
    fn qbittorrent_takes_any_bytes_or_refuses(text in prop_oneof![
        "(?s).{0,200}",
        "(\\[|\\]|=|;|%|\\\\|/|\"|\\[\\]|\r|\n|\u{feff}| |Preferences|preferences|General|WebUI|webui|Address|Username|Password_PBKDF2|x){0,60}",
    ]) {
        if let Ok(out) = qbittorrent_conf(Some(&text), &Username::default(), fixed_hash()) {
            // Whatever it accepts, it can read back with our keys once.
            assert_ours_once(&ini_entries(&out), &out);
        }
    }

    #[test]
    fn usernames_are_refused_or_round_trip(s in "(?s).{0,70}") {
        if let Ok(u) = Username::parse(&s) {
            let out = qbittorrent_conf(None, &u, fixed_hash()).unwrap();
            let entries = ini_entries(&out);
            prop_assert!(entries.contains(&(OURS[4].to_owned(), s.clone())));
            prop_assert_eq!(entries.len(), 5);
        }
    }

    #[test]
    fn prowlarr_output_parses_with_our_keys_once(children in xml_children()) {
        let mut existing = String::from("<Config>");
        for (nested, n, v) in &children {
            if *nested {
                existing.push_str(&format!("\n  <X><{n}>{v}</{n}></X>"));
            } else {
                existing.push_str(&format!("\n  <{n}>{v}</{n}>"));
            }
        }
        existing.push_str("\n</Config>");
        let nested_ours = children.iter().any(|(nested, n, _)| *nested && PROWLARR_OURS.contains(&n.as_str()));
        let out = match prowlarr_config(Some(&existing), &Secret::new(KEY), LoginAsk::Always) {
            Ok((out, _)) => out,
            Err(ConfigError::Malformed { .. }) if nested_ours => return Ok(()),
            Err(e) => panic!("{e:?}"),
        };
        prop_assert!(!nested_ours);
        assert_prowlarr_keys_once(out.expose());
        let others = |v: Vec<(String, String)>| v.into_iter().filter(|(n, _)| !PROWLARR_OURS.contains(&n.as_str())).collect::<Vec<_>>();
        let before = children.iter().flat_map(|(nested, n, v)| {
            let mut e = Vec::new();
            if *nested {
                e.push(("X".to_owned(), String::new()));
            }
            e.push((n.clone(), v.clone()));
            e
        }).collect();
        prop_assert_eq!(others(xml_descendants(out.expose())), others(before));
    }

    #[test]
    fn prowlarr_takes_any_text_or_refuses(text in prop_oneof![
        "(?s).{0,200}",
        "(<|>|/|=|\"|&|;|!|-|\\?| |\n|Config|ApiKey|BindAddress|Port|amp|x){0,60}",
    ]) {
        if let Ok((out, _)) = prowlarr_config(Some(&text), &Secret::new(KEY), LoginAsk::Always) {
            assert_prowlarr_keys_once(out.expose());
        }
    }

    #[test]
    fn api_keys_are_refused_or_round_trip(s in "(?s).{0,40}") {
        if let Ok((out, _)) = prowlarr_config(None, &Secret::new(s.clone()), LoginAsk::Always) {
            let got = xml_descendants(out.expose());
            prop_assert!(got.contains(&("ApiKey".to_owned(), s.clone())));
        }
    }
}

/// X-vpn-companions: qBittorrent's interface keys, as plain text.
fn interface_conf(existing: Option<&str>, name: &str) -> Result<String, ConfigError> {
    let iface = lodestar_companions::configure::InterfaceName::parse(name).unwrap();
    lodestar_companions::config_files::qbittorrent_interface_conf(existing, &iface)
        .map(|s| s.expose().to_owned())
}

#[test]
fn qbittorrent_interface_into_a_new_file() {
    assert_eq!(
        interface_conf(None, "wg0").unwrap(),
        "[BitTorrent]\nSession\\Interface=wg0\nSession\\InterfaceAddress=\nSession\\InterfaceName=wg0\n"
    );
}

/// Into the existing `[BitTorrent]`, replacing an earlier binding and
/// keeping everything else, the credential keys included; a second run
/// changes nothing.
#[test]
fn qbittorrent_interface_keeps_every_other_key() {
    let creds = qbittorrent_conf(None, &Username::default(), fixed_hash()).unwrap();
    let existing = format!(
        "[BitTorrent]\nSession\\Interface=eth0\nSession\\Port=6881\n\n{creds}\n[LegalNotice]\nAccepted=true\n"
    );
    let out = interface_conf(Some(&existing), "tun0").unwrap();
    assert_eq!(
        out,
        format!(
            "[BitTorrent]\nSession\\Interface=tun0\nSession\\Port=6881\nSession\\InterfaceAddress=\nSession\\InterfaceName=tun0\n\n{creds}\n[LegalNotice]\nAccepted=true\n"
        )
    );
    assert_eq!(interface_conf(Some(&out), "tun0").unwrap(), out);
    // And the credential writer keeps the binding.
    let again = qbittorrent_conf(Some(&out), &Username::default(), fixed_hash()).unwrap();
    assert_eq!(again, out);
}

/// Qt's other spellings of the same keys are found, never written twice,
/// and a key or section differing only in case is refused.
#[test]
fn qbittorrent_interface_finds_its_keys_and_refuses_lookalikes() {
    let out = interface_conf(
        Some("[General]\nBitTorrent\\Session\\Interface=eth0\nBitTorrent/Session/InterfaceName=eth0\n"),
        "wg0",
    )
    .unwrap();
    assert_eq!(
        out,
        "[General]\nBitTorrent\\Session\\Interface=wg0\nBitTorrent/Session/InterfaceName=wg0\n\n[BitTorrent]\nSession\\InterfaceAddress=\n"
    );
    for (bad, line) in [
        ("[BitTorrent]\nsession\\interface=eth0\n", Some(2)),
        ("[bittorrent]\nSession\\Port=1\n", Some(1)),
    ] {
        match interface_conf(Some(bad), "wg0") {
            Err(ConfigError::Malformed { line: l, .. }) => assert_eq!(l, line, "{bad:?}"),
            other => panic!("{bad:?}: {other:?}"),
        }
    }
}
