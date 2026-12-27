use super::{Info, Kind, check, not_a_folder};
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{AtFlags, OFlag, open, openat, readlinkat},
    libc,
    sys::stat::{FileStat, Mode, SFlag, fstat, fstatat, mkdirat},
    unistd::{AccessFlags, UnlinkatFlags, faccessat, unlinkat},
};
use std::{
    ffi::CString,
    fs::File,
    io,
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
};

/// Every name is a valid one on macOS.
pub(super) fn refused(_: &str) -> bool {
    false
}

/// A link that `O_NOFOLLOW` stops gives `ELOOP`.
fn error(e: Errno) -> io::Error {
    match e {
        Errno::ELOOP => not_a_folder(),
        e => e.into(),
    }
}

fn info(stat: &FileStat) -> Info {
    let kind = match SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT {
        SFlag::S_IFREG => Kind::File,
        SFlag::S_IFDIR => Kind::Folder,
        SFlag::S_IFLNK => Kind::Link,
        _ => Kind::Other,
    };
    Info { kind, size: stat.st_size as u64, modified: stat.st_mtime }
}

pub fn links(file: &File) -> io::Result<u64> {
    Ok(fstat(file)?.st_nlink as u64)
}

pub struct Folder(OwnedFd);

/// Holds the lock of a folder until it ends.
pub struct Lock<'a>(&'a Folder);

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        // SAFETY: the folder is open while its lock lives.
        unsafe { libc::flock(self.0.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Folder {
    /// The path itself may lead through links.
    pub fn open(path: &Path) -> io::Result<Folder> {
        Ok(Folder(open(path, OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC, Mode::empty())?))
    }

    pub fn folder(&self, name: &str) -> io::Result<Folder> {
        check(name)?;
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        openat(&self.0, name, flags, Mode::empty()).map(Folder).map_err(error)
    }

    /// The names that are gone before their turn are left out.
    pub fn entries(&self) -> io::Result<Vec<(String, Info)>> {
        let mut dir = Dir::openat(
            &self.0,
            ".",
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?;
        let mut names = vec![];
        for entry in dir.iter() {
            let name = entry?.file_name().to_owned();
            if !matches!(name.to_bytes(), b"." | b"..") {
                names.push(name);
            }
        }
        let mut entries = vec![];
        for name in names {
            match fstatat(&dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
                Err(Errno::ENOENT) => {}
                stat => entries.push((name.to_string_lossy().into_owned(), info(&stat?))),
            }
        }
        Ok(entries)
    }

    pub fn info(&self, name: &str) -> io::Result<Info> {
        check(name)?;
        Ok(info(&fstatat(&self.0, name, AtFlags::AT_SYMLINK_NOFOLLOW)?))
    }

    /// For reading. A folder or a pipe opens too, as its kind says.
    pub fn file(&self, name: &str) -> io::Result<(File, Info)> {
        check(name)?;
        // Without `O_NONBLOCK` a pipe would wait for a writer.
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let file = File::from(openat(&self.0, name, flags, Mode::empty()).map_err(error)?);
        let info = info(&fstat(&file)?);
        Ok((file, info))
    }

    /// Where a link points, as it was written.
    pub fn target(&self, name: &str) -> io::Result<String> {
        check(name)?;
        Ok(readlinkat(&self.0, name)?.to_string_lossy().into_owned())
    }

    /// A rename would replace a file that the user protected.
    pub fn writable(&self, name: &str) -> io::Result<bool> {
        check(name)?;
        Ok(faccessat(&self.0, name, AccessFlags::W_OK, AtFlags::empty()).is_ok())
    }

    pub fn make(&self, name: &str) -> io::Result<()> {
        check(name)?;
        Ok(mkdirat(&self.0, name, Mode::from_bits_truncate(0o777))?)
    }

    /// A new file for writing. With `like` it gets the permissions of that file, else those of the
    /// user's umask.
    pub fn create(&self, name: &str, like: Option<&File>) -> io::Result<File> {
        check(name)?;
        let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        // Until it has the permissions of `like`, nobody else reads it.
        let first = if like.is_some() { 0o600 } else { 0o666 };
        let file = File::from(openat(&self.0, name, flags, Mode::from_bits_truncate(first)).map_err(error)?);
        if let Some(like) = like {
            file.set_permissions(like.metadata()?.permissions())?;
        }
        Ok(file)
    }

    /// Without `replace` it fails if `to` exists, in one step with the rename.
    pub fn rename(&self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        check(from)?;
        check(to)?;
        let (from, to, dir) = (CString::new(from)?, CString::new(to)?, self.0.as_raw_fd());
        let (from, to) = (from.as_ptr(), to.as_ptr());
        // SAFETY: both names end with a zero and live until the end of the call, like the folder.
        let done = unsafe {
            match replace {
                true => libc::renameat(dir, from, dir, to),
                false => libc::renameatx_np(dir, from, dir, to, libc::RENAME_EXCL),
            }
        };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// A file, not a folder.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        check(name)?;
        Ok(unlinkat(&self.0, name, UnlinkatFlags::NoRemoveDir)?)
    }

    /// Waits for the other processes that lock this folder.
    pub fn lock(&self) -> io::Result<Lock<'_>> {
        // SAFETY: the folder is open.
        match unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_EX) } {
            0 => Ok(Lock(self)),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
