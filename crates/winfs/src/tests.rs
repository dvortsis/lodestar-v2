use super::*;
use proptest::prelude::*;

#[test]
fn plain_names_pass() {
    for name in [
        "result.json",
        ".result.json.tmp",
        ".lock",
        "lodestar.db-wal",
        "a b",
        "é",
    ] {
        check_name(name).unwrap();
    }
    check_name(&"x".repeat(MAX_NAME)).unwrap();
}

#[test]
fn anything_but_one_plain_name_is_refused() {
    let long = "x".repeat(MAX_NAME + 1);
    for name in [
        "", ".", "..", "a\\b", "a/b", "a:b", "x::$DATA", "a\0b", "a\nb", "\u{1f}", "a.", "a ",
        &long,
    ] {
        let e = check_name(name).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{name:?}");
    }
    // The limit counts UTF-16 units, not characters or bytes.
    check_name(&"😀".repeat(MAX_NAME / 2)).unwrap();
    assert!(check_name(&"😀".repeat(MAX_NAME / 2 + 1)).is_err());
}

proptest! {
    /// A name that passes is exactly one component: no separator, stream
    /// or control character, not a position, nothing Windows would trim.
    #[test]
    fn a_passing_name_is_one_component(name in "\\PC{0,300}") {
        if check_name(&name).is_ok() {
            prop_assert!(!name.is_empty());
            prop_assert!(name.encode_utf16().count() <= MAX_NAME);
            prop_assert!(!name.contains(['\\', '/', ':']));
            prop_assert!(name.chars().all(|c| c >= ' '));
            prop_assert!(name != "." && name != "..");
            prop_assert!(!name.ends_with([' ', '.']));
        }
    }

    #[test]
    fn a_separator_anywhere_is_refused(
        a in "[a-z]{0,8}",
        b in "[a-z]{0,8}",
        sep in prop::sample::select(vec!['\\', '/', ':', '\0', '\t']),
    ) {
        let name = format!("{a}{sep}{b}");
        prop_assert!(check_name(&name).is_err());
    }
}

#[cfg(windows)]
mod windows {
    use super::super::*;
    use std::fs::{self, File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    const SHARE_ALL: u32 = 0x7;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;

    /// A folder handle that, unlike a pin, lets the folder be renamed, so
    /// a test can move it away from its path.
    fn loose(dir: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .custom_flags(BACKUP_SEMANTICS)
            .open(dir)
            .unwrap()
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn new_file() -> Beneath {
        Beneath {
            disposition: Disposition::Create,
            write: true,
            ..Beneath::file()
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn every_open_allows_identification_only() {
        use windows_sys::Win32::Security::{SECURITY_QUALITY_OF_SERVICE, SecurityIdentification};
        let q = crate::windows::quality_of_service();
        assert_eq!(q.Length as usize, size_of::<SECURITY_QUALITY_OF_SERVICE>());
        assert_eq!(q.ImpersonationLevel, SecurityIdentification);
        assert_eq!(q.ContextTrackingMode, 0, "static tracking");
        assert!(q.EffectiveOnly);
    }

    #[test]
    fn create_write_rename_and_delete_round_trip() {
        use std::io::{Read, Write};
        let tmp = tempfile::tempdir().unwrap();
        let dir = loose(tmp.path());
        let f = open_deletable(&dir, ".a.tmp", &new_file()).unwrap();
        f.file().write_all(b"one").unwrap();
        f.file().sync_all().unwrap();
        // A second create of the same name is refused, never truncating.
        let e = open(&dir, ".a.tmp", &new_file()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        fs::write(tmp.path().join("a"), b"old").unwrap();
        rename(&f, &dir, "a").unwrap();
        drop(f);
        assert_eq!(entries(tmp.path()), ["a"]);
        let mut back = String::new();
        open(&dir, "a", &Beneath::file())
            .unwrap()
            .read_to_string(&mut back)
            .unwrap();
        assert_eq!(back, "one");
        remove(&dir, "a").unwrap();
        assert!(entries(tmp.path()).is_empty());
        let e = remove(&dir, "a").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        let e = open(&dir, "a", &Beneath::file()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_opens_only_as_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("file"), b"x").unwrap();
        let dir = loose(tmp.path());
        let sub = open(&dir, "sub", &Beneath::dir()).unwrap();
        assert!(sub.metadata().unwrap().is_dir());
        assert!(open(&dir, "sub", &Beneath::file()).is_err());
        assert!(open(&dir, "file", &Beneath::dir()).is_err());
        // Opened beneath the folder it names, too.
        open(&sub, "x", &new_file()).unwrap();
        assert_eq!(entries(&tmp.path().join("sub")), ["x"]);
    }

    /// Every operation lands in the folder the handle holds, whatever its
    /// old path now leads to: here the folder is moved and a junction to
    /// another folder takes its path.
    #[test]
    fn operations_follow_the_handle_never_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("held");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&path).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        fs::write(path.join("keep"), b"inside").unwrap();
        fs::write(elsewhere.join("keep"), b"outside").unwrap();
        let dir = loose(&path);
        let moved = tmp.path().join("moved");
        fs::rename(&path, &moved).unwrap();
        junction(&path, &elsewhere);

        let f = open_deletable(&dir, ".n.tmp", &new_file()).unwrap();
        rename(&f, &dir, "keep").unwrap();
        drop(f);
        remove(&dir, "keep").unwrap();
        open(&dir, "new", &new_file()).unwrap();

        assert_eq!(entries(&moved), ["new"]);
        assert_eq!(entries(&elsewhere), ["keep"]);
        assert_eq!(fs::read(elsewhere.join("keep")).unwrap(), b"outside");
    }

    /// A link or junction with the name is opened as itself and refused,
    /// never followed; removing one removes the link alone.
    #[test]
    fn a_link_in_place_of_the_entry_is_never_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        fs::write(&secret, b"untouched").unwrap();
        let dir = loose(tmp.path());

        junction(&tmp.path().join("j"), outside.path());
        assert!(open(&dir, "j", &Beneath::dir()).is_err());
        assert!(open(&dir, "j", &Beneath::file()).is_err());
        assert!(remove(&dir, "j").is_err());

        // GitHub's Windows runners are administrators, who may make one.
        std::os::windows::fs::symlink_file(&secret, tmp.path().join("s")).unwrap();
        let e = open(&dir, "s", &Beneath::file()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
        assert!(open(&dir, "s", &new_file()).is_err());
        remove(&dir, "s").unwrap();
        assert!(!tmp.path().join("s").exists());
        assert_eq!(fs::read(&secret).unwrap(), b"untouched");
        assert_eq!(entries(outside.path()), ["secret"]);
    }

    #[test]
    fn a_bad_name_is_refused_before_any_call() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = loose(tmp.path());
        for name in ["..\\x", "x:s", "..", "a."] {
            let e = open(&dir, name, &new_file()).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        let f = open_deletable(&dir, "f", &new_file()).unwrap();
        assert!(rename(&f, &dir, "..\\f").is_err());
        assert_eq!(entries(tmp.path()), ["f"]);
        assert!(
            entries(tmp.path().parent().unwrap())
                .iter()
                .all(|n| n != "f")
        );
    }

    /// The `Ex` classes come first; only a filesystem's "not this class"
    /// statuses fall back to the plain ones, which keep `RootDirectory`.
    /// (CI has no FAT volume to run the plain classes on.)
    #[test]
    fn the_class_falls_back_only_when_the_filesystem_lacks_it() {
        use super::super::windows::{Form, disposition_info, falls_back, rename_info};
        use windows_sys::Wdk::Storage::FileSystem::{
            FILE_RENAME_INFORMATION, FileDispositionInformation, FileDispositionInformationEx,
            FileRenameInformation, FileRenameInformationEx,
        };
        for status in [0xC000_000Du32, 0xC000_00BB, 0xC000_0003, 0xC000_0010] {
            assert!(falls_back(status as i32), "{status:#x}");
        }
        // Not found, access denied, sharing violation, name collision.
        for status in [0xC000_0034u32, 0xC000_0022, 0xC000_0043, 0xC000_0035, 0] {
            assert!(!falls_back(status as i32), "{status:#x}");
        }

        let name: Vec<u16> = "ab".encode_utf16().collect();
        let root = 0x1234usize as windows_sys::Win32::Foundation::HANDLE;
        let (class, ex) = rename_info(Form::Ex, root, &name).unwrap();
        assert_eq!(class, FileRenameInformationEx);
        let (class, plain) = rename_info(Form::Plain, root, &name).unwrap();
        assert_eq!(class, FileRenameInformation);
        let (ex, plain) = (ex.bytes(), plain.bytes());
        assert_eq!(ex.len(), plain.len());
        // The flags (replace | POSIX) or the one ReplaceIfExists byte.
        assert_eq!(&ex[..4], &3u32.to_ne_bytes());
        assert_eq!(&plain[..4], &[1, 0, 0, 0]);
        // The same root, length and name (and its NUL) after them.
        assert_eq!(ex[4..], plain[4..]);
        let root_at = std::mem::offset_of!(FILE_RENAME_INFORMATION, RootDirectory);
        assert_eq!(&ex[root_at..root_at + 8], &0x1234usize.to_ne_bytes());
        assert_eq!(&ex[ex.len() - 6..], &[b'a', 0, b'b', 0, 0, 0]);
        assert_eq!(ex.as_ptr() as usize % 8, 0);

        let (class, ex) = disposition_info(Form::Ex).unwrap();
        assert_eq!(class, FileDispositionInformationEx);
        assert_eq!(ex.bytes(), &3u32.to_ne_bytes()[..]);
        let (class, plain) = disposition_info(Form::Plain).unwrap();
        assert_eq!(class, FileDispositionInformation);
        assert_eq!(plain.bytes(), &[1u8][..]);
    }

    /// An open the kernel refuses is an error carrying the mapped Win32
    /// code, never a fallback; a success without a handle is an error too.
    #[test]
    fn a_refused_open_is_an_error_never_a_fallback() {
        use super::super::windows::status_error;
        let e = status_error(0xC000_000Du32 as i32, 87, "x");
        assert_eq!(e.raw_os_error(), Some(87));
        let e = status_error(0, 0, "x");
        assert!(e.raw_os_error().is_none());
    }

    /// A handle held by `open` can't be deleted or renamed by another
    /// opener: `FILE_SHARE_DELETE` is never granted.
    #[test]
    fn an_open_entry_cant_be_deleted_meanwhile() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = loose(tmp.path());
        let held = open(&dir, "held", &new_file()).unwrap();
        assert!(fs::remove_file(tmp.path().join("held")).is_err());
        assert!(fs::rename(tmp.path().join("held"), tmp.path().join("gone")).is_err());
        drop(held);
        fs::remove_file(tmp.path().join("held")).unwrap();
    }
}
