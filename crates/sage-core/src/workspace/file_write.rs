//! Open a target without following a replacement symlink after the policy check.
//! Only regular files are truncated, and only after their handle is inspected.
use super::Workspace;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

impl Workspace {
    pub(crate) fn write_checked(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let target = super::real_path(path)?;
        self.check_canonical_writable(&target)
            .map_err(io::Error::other)?;
        let mut file = open_target(&target)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        file.set_len(0)?;
        file.write_all(contents)
    }
}

#[cfg(unix)]
fn open_target(path: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;
    let mut dir = File::open("/")?;
    let mut parts = path
        .strip_prefix("/")
        .map_err(io::Error::other)?
        .components()
        .peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes())?;
        let leaf = parts.peek().is_none();
        let flags = libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if leaf {
                libc::O_WRONLY | libc::O_CREAT | libc::O_NONBLOCK
            } else {
                libc::O_RDONLY | libc::O_DIRECTORY
            };
        // SAFETY: dir stays alive, name is NUL terminated, and ownership of a
        // successful fd is transferred exactly once. No open uses O_TRUNC.
        let open = || unsafe {
            libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o666 as libc::c_uint)
        };
        let mut fd = open();
        if fd < 0 && !leaf && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            let made = unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) };
            if made < 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
                return Err(io::Error::last_os_error());
            }
            fd = open();
        }
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        if leaf {
            return Ok(file);
        }
        dir = file;
    }
    Err(io::Error::other("expected an absolute file path"))
}

#[cfg(windows)]
fn open_target(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    // Refuse to follow reparse points; deny sharing of writes and deletes on
    // inspected ancestors until the handle to the leaf has been acquired.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE: u32 = 0x400;
    let mut pinned = Vec::new();
    let mut dirs: Vec<_> = path.ancestors().skip(1).collect();
    dirs.reverse();
    for dir in dirs {
        let open = || {
            OpenOptions::new()
                .access_mode(0x80)
                .share_mode(1)
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                .open(dir)
        };
        let handle = match open() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match std::fs::create_dir(dir) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                    _ => {}
                }
                open()?
            }
            result => result?,
        };
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE != 0 {
            return Err(io::Error::other("directory changed or is a reparse point"));
        }
        pinned.push(handle);
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(1)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & REPARSE != 0 {
        return Err(io::Error::other("file changed or is a reparse point"));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_target(_: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "safe file writes are not supported on this platform",
    ))
}
