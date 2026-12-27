//! The files below one open folder, one name at a time, without following a link. A link or a junction
//! that appears meanwhile is seen as a link and leads nowhere, so the addons stay in the project.
//!
//! Every call that takes a name gives `InvalidInput` for a name that cannot be one entry of this folder,
//! and `NotADirectory` for a link, or for a file where a folder is needed.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    File,
    Folder,
    Link,
    /// A pipe, a socket or a device.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub kind: Kind,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
}

fn not_a_folder() -> io::Error {
    io::Error::new(io::ErrorKind::NotADirectory, "a link, or a file where a folder is needed")
}

/// `.` and `..` would stay in the folder or leave it, and `/` would reach further.
fn check(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) || refused(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} is not a name of a file here"),
        ));
    }
    Ok(())
}
