//! The Windows operations. Every call takes the folder as a handle and one
//! name checked by [`check_name`]; nothing here resolves a path.

use std::fs::File;
use std::io;
use std::mem::offset_of;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_DELETE, FILE_DISPOSITION_INFORMATION,
    FILE_DISPOSITION_INFORMATION_EX, FILE_DISPOSITION_POSIX_SEMANTICS, FILE_INFORMATION_CLASS,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
    FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT,
    FileDispositionInformation, FileDispositionInformationEx, FileRenameInformation,
    FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_INVALID_DEVICE_REQUEST,
    STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NOT_SUPPORTED, UNICODE_STRING,
};
use windows_sys::Win32::Security::{
    SECURITY_QUALITY_OF_SERVICE, SECURITY_STATIC_TRACKING, SecurityIdentification,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::check_name;

/// What [`open`] opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A file; a folder of that name is refused.
    File,
    /// A folder; a file of that name is refused.
    Dir,
}

/// Whether [`open`] creates the entry or opens one that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Creates it; one that exists already is refused (`AlreadyExists`).
    Create,
    /// Opens it; one that's missing is refused (`NotFound`).
    Open,
}

/// How [`open`] opens one entry. Reading its attributes and waiting on it
/// are always allowed; `FILE_SHARE_DELETE` is never granted. `DELETE`
/// access comes only with [`open_deletable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Beneath {
    pub kind: Kind,
    pub disposition: Disposition,
    pub read: bool,
    pub write: bool,
    /// Lets other handles write the entry meanwhile (`FILE_SHARE_WRITE`).
    pub share_write: bool,
}

impl Beneath {
    /// An existing file, read only.
    pub fn file() -> Beneath {
        Beneath {
            kind: Kind::File,
            disposition: Disposition::Open,
            read: true,
            write: false,
            share_write: false,
        }
    }

    /// An existing folder, read only.
    pub fn dir() -> Beneath {
        Beneath {
            kind: Kind::Dir,
            ..Beneath::file()
        }
    }

    fn access(&self, delete: bool) -> u32 {
        let mut access = SYNCHRONIZE | FILE_READ_ATTRIBUTES;
        if self.read {
            access |= FILE_GENERIC_READ;
        }
        if self.write {
            access |= FILE_GENERIC_WRITE;
        }
        if delete {
            access |= DELETE;
        }
        access
    }

    fn share(&self) -> u32 {
        if self.share_write {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ
        }
    }

    fn options(&self) -> u32 {
        let kind = match self.kind {
            Kind::File => FILE_NON_DIRECTORY_FILE,
            Kind::Dir => FILE_DIRECTORY_FILE,
        };
        kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT
    }
}

/// A file opened with `DELETE` access ([`open_deletable`]): the only kind
/// [`rename`] and [`delete`] take, so a handle without that access can't
/// reach them.
#[derive(Debug)]
pub struct Deletable(File);

impl Deletable {
    pub fn file(&self) -> &File {
        &self.0
    }
}

/// Whether a reparse point under the name is refused once opened, or
/// opened as itself and kept (only [`remove`], to delete a link itself).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Links {
    Refuse,
    AsThemselves,
}

/// The quality of service every open passes: identification only,
/// static tracking, effective only.
pub(crate) fn quality_of_service() -> SECURITY_QUALITY_OF_SERVICE {
    SECURITY_QUALITY_OF_SERVICE {
        Length: size_of::<SECURITY_QUALITY_OF_SERVICE>() as u32,
        ImpersonationLevel: SecurityIdentification,
        ContextTrackingMode: u8::from(SECURITY_STATIC_TRACKING),
        EffectiveOnly: true,
    }
}

/// Opens or creates `name` directly inside the folder `dir` holds, as
/// [`Beneath`] says. The name is one component, looked up in `dir`'s own
/// folder object, so there is no component on the way to resolve. The
/// entry is opened as itself, and a reparse point under the name (a link
/// or junction) is refused. A created file inherits the folder's ACL. Any
/// refused open is an error; nothing falls back to a path.
pub fn open(dir: &File, name: &str, how: &Beneath) -> io::Result<File> {
    nt_open(dir, name, how, false, Links::Refuse)
}

/// [`open`] with `DELETE` access as well, for [`rename`] and [`delete`].
pub fn open_deletable(dir: &File, name: &str, how: &Beneath) -> io::Result<Deletable> {
    nt_open(dir, name, how, true, Links::Refuse).map(Deletable)
}

fn nt_open(dir: &File, name: &str, how: &Beneath, delete: bool, links: Links) -> io::Result<File> {
    check_name(name)?;
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    // At most 255 units (checked), so 510 bytes fit a u16.
    let bytes = (wide.len() * 2) as u16;
    let object = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let quality = quality_of_service();
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle() as HANDLE,
        ObjectName: &raw const object,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: (&raw const quality).cast(),
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut handle: HANDLE = ptr::null_mut();
    let disposition = match how.disposition {
        Disposition::Create => FILE_CREATE,
        Disposition::Open => FILE_OPEN,
    };
    // SAFETY: every pointer NtCreateFile reads points at a local of this
    // frame that outlives the call: `attributes`, which names `object`,
    // whose buffer is `wide` (`bytes` long, not NUL-terminated, as
    // UNICODE_STRING allows), and `quality`, a SECURITY_QUALITY_OF_SERVICE
    // on the stack for the whole call, its `Length` its own size;
    // `status_block` and `handle` are written
    // only. `RootDirectory` is `dir`'s handle, open for the whole call
    // because `dir` is borrowed. No allocation size, security descriptor
    // or extended attributes are passed (null, 0). The handle is wrapped
    // in a `File` only when the status is a success (non-negative) *and*
    // the handle isn't null, so an informational status can never wrap a
    // null handle, and the `File` owns a handle NtCreateFile just opened
    // that nothing else holds. Otherwise no `File` is made (on failure no
    // handle was returned) and the status is mapped by
    // RtlNtStatusToDosError, which takes and returns plain integers.
    #[allow(unsafe_code)]
    let opened = unsafe {
        let status = NtCreateFile(
            &raw mut handle,
            how.access(delete),
            &raw const attributes,
            &raw mut status_block,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            how.share(),
            disposition,
            how.options(),
            ptr::null(),
            0,
        );
        if status >= 0 && !handle.is_null() {
            Ok(File::from_raw_handle(handle))
        } else {
            Err((status, RtlNtStatusToDosError(status)))
        }
    };
    let file = opened.map_err(|(status, dos)| status_error(status, dos, name))?;
    if links == Links::Refuse
        && file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name:?} is a link or junction"),
        ));
    }
    Ok(file)
}

/// The error an `NtCreateFile` status means: a success without a handle
/// can't be used, and the rest are the Win32 error the status maps to
/// (`dos`).
pub(crate) fn status_error(status: i32, dos: u32, name: &str) -> io::Error {
    if status >= 0 {
        return io::Error::other(format!("{name:?}: opened without a handle"));
    }
    io::Error::from_raw_os_error(dos as i32)
}

/// A buffer of `size` zeroed bytes whose start is aligned to `align`, for
/// one information class's structure.
#[derive(Debug)]
pub(crate) struct Aligned {
    raw: Vec<u8>,
    skip: usize,
    size: usize,
}

impl Aligned {
    /// Refused, never misaligned, if `align_offset` gives no offset that
    /// fits (its documentation allows that).
    fn new(size: usize, align: usize) -> io::Result<Aligned> {
        let raw = vec![0u8; size + align];
        let skip = raw.as_ptr().align_offset(align);
        if skip >= align {
            return Err(io::Error::other("can't align an information buffer"));
        }
        Ok(Aligned { raw, skip, size })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.raw[self.skip..self.skip + self.size]
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.raw[self.skip + at..self.skip + at + bytes.len()].copy_from_slice(bytes);
    }
}

/// Which form of a class a call uses: the `Ex` one, or the plain one a
/// filesystem without it (FAT, exFAT, some shares) takes instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Ex,
    Plain,
}

/// Whether an `Ex` class's status means the filesystem lacks that class,
/// so the plain one is tried.
pub(crate) fn falls_back(status: i32) -> bool {
    matches!(
        status,
        STATUS_INVALID_PARAMETER
            | STATUS_NOT_SUPPORTED
            | STATUS_INVALID_INFO_CLASS
            | STATUS_INVALID_DEVICE_REQUEST
    )
}

/// FILE_RENAME_INFORMATION for `name` beneath `root`, replacing what's
/// there: `Ex` sets REPLACE_IF_EXISTS | POSIX_SEMANTICS in `Flags`; plain
/// sets `ReplaceIfExists` (the union's first byte). Laid out by
/// `offset_of!`, with the name followed by a NUL that `FileNameLength`
/// doesn't count.
pub(crate) fn rename_info(
    form: Form,
    root: HANDLE,
    name: &[u16],
) -> io::Result<(FILE_INFORMATION_CLASS, Aligned)> {
    let at = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let mut buf = Aligned::new(
        at + (name.len() + 1) * 2,
        align_of::<FILE_RENAME_INFORMATION>(),
    )?;
    let union = offset_of!(FILE_RENAME_INFORMATION, Anonymous);
    let class = match form {
        Form::Ex => {
            let flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
            buf.put(union, &flags.to_ne_bytes());
            FileRenameInformationEx
        }
        Form::Plain => {
            buf.put(union, &[1]);
            FileRenameInformation
        }
    };
    buf.put(
        offset_of!(FILE_RENAME_INFORMATION, RootDirectory),
        &(root as usize).to_ne_bytes(),
    );
    buf.put(
        offset_of!(FILE_RENAME_INFORMATION, FileNameLength),
        &((name.len() * 2) as u32).to_ne_bytes(),
    );
    for (i, unit) in name.iter().enumerate() {
        buf.put(at + i * 2, &unit.to_ne_bytes());
    }
    Ok((class, buf))
}

/// FILE_DISPOSITION_INFORMATION(_EX) that deletes: `Ex` with DELETE |
/// POSIX_SEMANTICS (the name goes at once), plain with `DeleteFile`.
pub(crate) fn disposition_info(form: Form) -> io::Result<(FILE_INFORMATION_CLASS, Aligned)> {
    Ok(match form {
        Form::Ex => {
            let mut buf = Aligned::new(
                size_of::<FILE_DISPOSITION_INFORMATION_EX>(),
                align_of::<FILE_DISPOSITION_INFORMATION_EX>(),
            )?;
            let flags = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
            buf.put(
                offset_of!(FILE_DISPOSITION_INFORMATION_EX, Flags),
                &flags.to_ne_bytes(),
            );
            (FileDispositionInformationEx, buf)
        }
        Form::Plain => {
            let mut buf = Aligned::new(
                size_of::<FILE_DISPOSITION_INFORMATION>(),
                align_of::<FILE_DISPOSITION_INFORMATION>(),
            )?;
            buf.put(offset_of!(FILE_DISPOSITION_INFORMATION, DeleteFile), &[1]);
            (FileDispositionInformation, buf)
        }
    })
}

/// Sets one information class on `file`'s handle from `buf`
/// (`NtSetInformationFile`). A failure is its status, with the Win32 error
/// it maps to.
fn set_info(file: &File, class: FILE_INFORMATION_CLASS, buf: &Aligned) -> Result<(), (i32, u32)> {
    let bytes = buf.bytes();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: `bytes` is `bytes.len()` initialised bytes inside `buf`,
    // which is borrowed for the call, and that length is passed, so
    // nothing past it is read. Its start is aligned for the class's
    // structure: `Aligned::new` refuses rather than misaligns, and the
    // slice is bounds-checked. Its contents are plain integers laid out by
    // `offset_of!` (`rename_info`, `disposition_info`); the system checks
    // the length against the class and only reads the buffer, keeping no
    // pointer to it. A wrong value there could only make the call fail or
    // act on the handles involved, never touch memory outside `bytes`.
    // The only handle inside a buffer (a rename's `RootDirectory`) is a
    // folder handle the caller borrows for the call. `status_block` is a
    // local written only. `file` is borrowed too, so its handle is open.
    // RtlNtStatusToDosError takes and returns plain integers.
    #[allow(unsafe_code)]
    unsafe {
        let status = NtSetInformationFile(
            file.as_raw_handle() as HANDLE,
            &raw mut status_block,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            class,
        );
        if status >= 0 {
            Ok(())
        } else {
            Err((status, RtlNtStatusToDosError(status)))
        }
    }
}

/// [`set_info`] with the `Ex` form, then with the plain one when the
/// filesystem lacks the `Ex` class ([`falls_back`]).
fn set_either(
    file: &File,
    info: impl Fn(Form) -> io::Result<(FILE_INFORMATION_CLASS, Aligned)>,
) -> io::Result<()> {
    let (class, buf) = info(Form::Ex)?;
    let result = match set_info(file, class, &buf) {
        Err((status, _)) if falls_back(status) => {
            let (class, buf) = info(Form::Plain)?;
            set_info(file, class, &buf)
        }
        r => r,
    };
    result.map_err(|(_, dos)| io::Error::from_raw_os_error(dos as i32))
}

/// Renames `file` to `name` directly inside the folder `dir` holds,
/// replacing an existing file of that name. The new name is looked up
/// from `dir`'s folder object (`RootDirectory`), never through a path, in
/// either form.
pub fn rename(file: &Deletable, dir: &File, name: &str) -> io::Result<()> {
    check_name(name)?;
    let wide: Vec<u16> = name.encode_utf16().collect();
    let root = dir.as_raw_handle() as HANDLE;
    set_either(&file.0, |form| rename_info(form, root, &wide))
}

/// Deletes the entry `file` names, wherever a path now leads. With the
/// `Ex` class the name goes at once (POSIX semantics), even while other
/// handles keep it open; with the plain one, once the last handle closes.
pub fn delete(file: &Deletable) -> io::Result<()> {
    set_either(&file.0, disposition_info)
}

/// Removes the file `name` directly inside the folder `dir` holds. It's
/// opened as itself with `DELETE` access (`FILE_OPEN_REPARSE_POINT`), and
/// unlike [`open`] a file link there is kept rather than refused
/// (`Links::AsThemselves`), so [`delete`] by that handle removes the link
/// itself, never what it points at. A folder of that name (a junction
/// included) is refused by `FILE_NON_DIRECTORY_FILE`.
pub fn remove(dir: &File, name: &str) -> io::Result<()> {
    let file = nt_open(
        dir,
        name,
        &Beneath {
            read: false,
            share_write: true,
            ..Beneath::file()
        },
        true,
        Links::AsThemselves,
    )?;
    delete(&Deletable(file))
}
