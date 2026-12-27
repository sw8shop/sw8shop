//! Each name opens with `NtCreateFile` relative to the folder's handle, and `FILE_OPEN_REPARSE_POINT`
//! opens a symlink or a junction itself instead of what it points to.

use super::{Info, Kind, check, not_a_folder};
use std::{
    fs::{File, OpenOptions},
    io,
    marker::PhantomData,
    mem::{offset_of, size_of, zeroed},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_DELETE, FILE_DISPOSITION_INFORMATION_EX,
            FILE_DISPOSITION_POSIX_SEMANTICS, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
            FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS,
            FILE_STAT_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformationEx,
            FileRenameInformationEx, FileStatInformation, NtCreateFile, NtQueryInformationFile,
            NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            ERROR_NO_MORE_FILES, HANDLE, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
            WAIT_ABANDONED, WAIT_OBJECT_0,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
            FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx, SYNCHRONIZE,
        },
        System::{
            IO::{DeviceIoControl, IO_STATUS_BLOCK},
            Ioctl::FSCTL_GET_REPARSE_POINT,
            SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK},
            Threading::{CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject},
        },
    },
};

const FOLDER: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// What Windows refuses in a name or would read as more than a name: `:` opens a stream of a file, and
/// a device name opens the device.
pub(super) fn refused(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    device
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| c < ' ' || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

/// A symlink or a junction. Other reparse points, such as files of OneDrive, are what they hold.
fn kind_of(attributes: u32, tag: u32) -> Kind {
    const NAME_SURROGATE: u32 = 0x2000_0000;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0 {
        Kind::Link
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Folder
    } else {
        Kind::File
    }
}

/// From 100 ns since 1601.
fn seconds(time: i64) -> i64 {
    time / 10_000_000 - 11_644_473_600
}

fn status(status: i32) -> io::Result<()> {
    match status {
        0.. => Ok(()),
        // SAFETY: only converts a number.
        _ => Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)),
    }
}

fn stat(handle: HANDLE) -> io::Result<FILE_STAT_INFORMATION> {
    // SAFETY: both structures are plain data, and the handle is open.
    unsafe {
        let mut stat: FILE_STAT_INFORMATION = zeroed();
        let mut io: IO_STATUS_BLOCK = zeroed();
        let size = size_of::<FILE_STAT_INFORMATION>() as u32;
        status(NtQueryInformationFile(handle, &mut io, (&raw mut stat).cast(), size, FileStatInformation))?;
        Ok(stat)
    }
}

fn info(handle: HANDLE) -> io::Result<Info> {
    let stat = stat(handle)?;
    let kind = kind_of(stat.FileAttributes, stat.ReparseTag);
    Ok(Info { kind, size: stat.EndOfFile as u64, modified: seconds(stat.LastWriteTime) })
}

pub fn links(file: &File) -> io::Result<u64> {
    Ok(stat(file.as_raw_handle())?.NumberOfLinks.into())
}

fn set(handle: HANDLE, class: i32, data: &[u8]) -> io::Result<()> {
    // SAFETY: the data is the structure of the class, and the handle is open.
    unsafe {
        let mut io: IO_STATUS_BLOCK = zeroed();
        status(NtSetInformationFile(handle, &mut io, data.as_ptr().cast(), data.len() as u32, class))
    }
}

pub struct Folder(OwnedHandle);

/// Holds the lock of a folder until it ends, on the thread that took it.
pub struct Lock<'a>(OwnedHandle, PhantomData<(&'a Folder, *const ())>);

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread owns the mutex.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

impl Folder {
    /// The path itself may lead through links.
    pub fn open(path: &Path) -> io::Result<Folder> {
        let file =
            OpenOptions::new().access_mode(FOLDER).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
        Ok(Folder(file.into()))
    }

    /// `name` in this folder, never what a link points to.
    fn at(&self, name: &str, access: u32, disposition: u32, options: u32) -> io::Result<OwnedHandle> {
        check(name)?;
        let wide: Vec<u16> = name.encode_utf16().collect();
        let bytes =
            u16::try_from(wide.len() * 2).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: wide.as_ptr().cast_mut() };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.0.as_raw_handle(),
            ObjectName: &name,
            // As Windows opens a name everywhere else.
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: null(),
            SecurityQualityOfService: null(),
        };
        let mut handle = null_mut();
        // SAFETY: the name and the attributes live until the end of the call.
        unsafe {
            let mut io: IO_STATUS_BLOCK = zeroed();
            status(NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &attributes,
                &mut io,
                null(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                disposition,
                options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
                null(),
                0,
            ))?;
            Ok(OwnedHandle::from_raw_handle(handle))
        }
    }

    /// `name`, which must not be a link.
    fn reach(&self, name: &str, access: u32, options: u32) -> io::Result<(OwnedHandle, Info)> {
        let handle = self.at(name, access | FILE_READ_ATTRIBUTES, FILE_OPEN, options)?;
        let info = info(handle.as_raw_handle())?;
        if info.kind == Kind::Link {
            return Err(not_a_folder());
        }
        Ok((handle, info))
    }

    pub fn folder(&self, name: &str) -> io::Result<Folder> {
        Ok(Folder(self.reach(name, FOLDER, FILE_DIRECTORY_FILE)?.0))
    }

    /// From the listing itself, which knows the kind, the size and the time of each entry.
    pub fn entries(&self) -> io::Result<Vec<(String, Info)>> {
        // In `u64`, because each entry starts on 8 bytes.
        let mut buffer = vec![0u64; 8 << 10];
        let mut entries = vec![];
        let mut class = FileIdBothDirectoryRestartInfo;
        loop {
            let size = (buffer.len() * 8) as u32;
            // SAFETY: the buffer has the size that the call gets.
            if unsafe {
                GetFileInformationByHandleEx(self.0.as_raw_handle(), class, buffer.as_mut_ptr().cast(), size)
            } == 0
            {
                let e = io::Error::last_os_error();
                return match e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    true => Ok(entries),
                    false => Err(e),
                };
            }
            class = FileIdBothDirectoryInfo;
            let mut at = 0;
            loop {
                // SAFETY: Windows wrote whole entries from the start of the buffer, each at the offset that
                // the one before gives.
                let (entry, name) = unsafe {
                    let entry = buffer.as_ptr().cast::<u8>().add(at).cast::<FILE_ID_BOTH_DIR_INFO>();
                    let name =
                        entry.cast::<u8>().add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName)).cast::<u16>();
                    let entry = entry.read_unaligned();
                    (entry, std::slice::from_raw_parts(name, entry.FileNameLength as usize / 2))
                };
                let name = String::from_utf16_lossy(name);
                if name != "." && name != ".." {
                    // A reparse point gives its tag where the size of its extended attributes would be.
                    let kind = kind_of(entry.FileAttributes, entry.EaSize);
                    let info =
                        Info { kind, size: entry.EndOfFile as u64, modified: seconds(entry.LastWriteTime) };
                    entries.push((name, info));
                }
                match entry.NextEntryOffset {
                    0 => break,
                    next => at += next as usize,
                }
            }
        }
    }

    pub fn info(&self, name: &str) -> io::Result<Info> {
        info(self.at(name, FILE_READ_ATTRIBUTES, FILE_OPEN, 0)?.as_raw_handle())
    }

    /// For reading. A folder opens too, as its kind says.
    pub fn file(&self, name: &str) -> io::Result<(File, Info)> {
        let (handle, info) = self.reach(name, FILE_GENERIC_READ, 0)?;
        Ok((handle.into(), info))
    }

    /// Where a symlink or a junction points, as Windows shows it.
    pub fn target(&self, name: &str) -> io::Result<String> {
        let handle = self.at(name, FILE_READ_ATTRIBUTES, FILE_OPEN, 0)?;
        // The largest that a reparse point can be.
        let mut buffer = vec![0u16; 8 << 10];
        let mut got = 0;
        // SAFETY: the buffer has the size that the call gets.
        let read = unsafe {
            let size = (buffer.len() * 2) as u32;
            let out = buffer.as_mut_ptr().cast();
            DeviceIoControl(
                handle.as_raw_handle(),
                FSCTL_GET_REPARSE_POINT,
                null(),
                0,
                out,
                size,
                &mut got,
                null_mut(),
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        let tag = u32::from(buffer[0]) | u32::from(buffer[1]) << 16;
        // After the tag, its length and 2 bytes: the offsets and lengths of two names, in bytes. Then the
        // names, after 4 bytes of flags for a symlink.
        let names = match tag {
            IO_REPARSE_TAG_SYMLINK => 10,
            IO_REPARSE_TAG_MOUNT_POINT => 8,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "not a symlink or a junction")),
        };
        let text = |at: usize| {
            let (offset, length) = (buffer[4 + at] as usize / 2, buffer[5 + at] as usize / 2);
            buffer.get(names + offset..names + offset + length).map(String::from_utf16_lossy)
        };
        // The first is what Windows reads, the second what it shows. Some tools leave the second empty.
        match (text(2).filter(|shown| !shown.is_empty()), text(0)) {
            (Some(shown), _) => Ok(shown),
            (None, Some(read)) => Ok(read.trim_start_matches(r"\??\").to_owned()),
            _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }

    /// The read-only attribute protects a file on Windows.
    pub fn writable(&self, name: &str) -> io::Result<bool> {
        let handle = self.at(name, FILE_READ_ATTRIBUTES, FILE_OPEN, 0)?;
        Ok(stat(handle.as_raw_handle())?.FileAttributes & FILE_ATTRIBUTE_READONLY == 0)
    }

    pub fn make(&self, name: &str) -> io::Result<()> {
        self.at(name, FOLDER, FILE_CREATE, FILE_DIRECTORY_FILE).map(drop)
    }

    /// A new file for writing, with the permissions that the folder gives. `like` is for macOS.
    pub fn create(&self, name: &str, _like: Option<&File>) -> io::Result<File> {
        Ok(self.at(name, FILE_GENERIC_WRITE | DELETE, FILE_CREATE, FILE_NON_DIRECTORY_FILE)?.into())
    }

    /// Without `replace` it fails if `to` exists, in one step with the rename.
    pub fn rename(&self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        check(to)?;
        let file = self.at(from, DELETE, FILE_OPEN, 0)?;
        let to: Vec<u16> = to.encode_utf16().collect();
        let head = offset_of!(FILE_RENAME_INFORMATION, FileName);
        let size = (head + to.len() * 2).max(size_of::<FILE_RENAME_INFORMATION>());
        // In `u64`, because the structure starts on 8 bytes.
        let mut data = vec![0u64; size.div_ceil(8)];
        // SAFETY: the buffer holds the structure and the name after its start.
        let data = unsafe {
            let mut rename: FILE_RENAME_INFORMATION = zeroed();
            // So that it also replaces a file that another program holds open, as on macOS.
            rename.Anonymous.Flags =
                FILE_RENAME_POSIX_SEMANTICS | if replace { FILE_RENAME_REPLACE_IF_EXISTS } else { 0 };
            rename.RootDirectory = self.0.as_raw_handle();
            rename.FileNameLength = (to.len() * 2) as u32;
            data.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>().write(rename);
            data.as_mut_ptr()
                .cast::<u8>()
                .add(head)
                .cast::<u16>()
                .copy_from_nonoverlapping(to.as_ptr(), to.len());
            std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), size)
        };
        set(file.as_raw_handle(), FileRenameInformationEx, data)
    }

    /// A file, not a folder.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        let file = self.at(name, DELETE, FILE_OPEN, FILE_NON_DIRECTORY_FILE)?;
        let flags = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
        let data = FILE_DISPOSITION_INFORMATION_EX { Flags: flags };
        // SAFETY: the structure is plain data.
        let data = unsafe { std::slice::from_raw_parts((&raw const data).cast::<u8>(), size_of_val(&data)) };
        set(file.as_raw_handle(), FileDispositionInformationEx, data)
    }

    /// Waits for the other processes that lock this folder. A mutex named by the folder's identity,
    /// because Windows locks no folder.
    pub fn lock(&self) -> io::Result<Lock<'_>> {
        // SAFETY: the structure is plain data, and the handle is open.
        let id = unsafe {
            let mut id: BY_HANDLE_FILE_INFORMATION = zeroed();
            if GetFileInformationByHandle(self.0.as_raw_handle(), &mut id) == 0 {
                return Err(io::Error::last_os_error());
            }
            id
        };
        let name = format!(
            r"Global\sw8shop-folder-{:08x}-{:08x}{:08x}",
            id.dwVolumeSerialNumber, id.nFileIndexHigh, id.nFileIndexLow
        );
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends with a zero.
        let mutex = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if mutex.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Windows gave this handle.
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
        // An abandoned mutex is the lock of a process that ended, and now this one's.
        // SAFETY: the handle is open.
        match unsafe { WaitForSingleObject(mutex.as_raw_handle(), INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Lock(mutex, PhantomData)),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
