//! Files of a connected computer, saved on this one. The page of an addon names them and gives no place. That
//! page and that computer are not trusted: the host page asks the user first, every name is checked, nothing
//! is overwritten and no link is followed.

use crate::part;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::HashSet, fs::File, io::Write, path::Path};
use sw8_platform::folder::Folder;
use uuid::Uuid;

/// A panel that asks for more can fill the disk before the user sees it.
const MOST_FILES: usize = 3000;
const MOST_DEPTH: usize = 33;

#[derive(Deserialize, Clone, Debug)]
pub struct Wanted {
    pub name: String,
    files: Vec<One>,
}

#[derive(Deserialize, Clone, Debug)]
struct One {
    /// Of the action `part`.
    input: Map<String, Value>,
    /// The name of the download, and in a folder the way from there to the file.
    path: String,
    size: u64,
}

/// One component of a path, on every system. `Folder` refuses what else Windows cannot have. A control of the
/// writing direction can make a name read as another type of file.
fn plain(name: &str) -> bool {
    let bad = |c: char| {
        matches!(c, '/' | '\\' | ':' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            || c.is_control()
    };
    !matches!(name, "" | "." | "..") && !name.contains(bad)
}

impl Wanted {
    /// A single file has the name as its path. In a folder every path begins with the name.
    pub fn is_folder(&self) -> bool {
        !matches!(&self.files[..], [one] if one.path == self.name)
    }

    pub fn count(&self) -> usize {
        self.files.len()
    }

    pub fn size(&self) -> u64 {
        self.files.iter().fold(0, |sum, one| sum.saturating_add(one.size))
    }

    pub fn check(&self) -> Result<(), String> {
        let bad = |what: &str| Err(format!("{what:?} is not a name that can be saved here."));
        // A hidden entry would not be seen.
        if !plain(&self.name) || self.name.starts_with('.') {
            return bad(&self.name);
        }
        if self.files.len() > MOST_FILES {
            return Err("This folder is too large to download in one go.".into());
        }
        if !self.is_folder() {
            return Ok(());
        }
        for one in &self.files {
            let parts: Vec<&str> = one.path.split('/').collect();
            if parts.len() < 2
                || parts.len() > MOST_DEPTH
                || parts[0] != self.name
                || !parts.iter().all(|p| plain(p))
            {
                return bad(&one.path);
            }
        }
        Ok(())
    }

    /// Writes a new entry into `to` and gives its name. `run` runs the action `part`. `progress` gets the
    /// bytes so far and ends the download with `false`.
    pub fn save(
        &self,
        to: &Path,
        run: impl Fn(&str, Value) -> Result<String, String>,
        mut progress: impl FnMut(u64) -> bool,
    ) -> Result<String, String> {
        self.check()?;
        std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
        let folder = Folder::open(to).map_err(|e| e.to_string())?;
        let temp = format!(".sw8-download-{}", Uuid::new_v4());
        let mut written = 0;
        let mut fill = |one: &One, mut file: File| -> Result<(), String> {
            let mut offset = 0;
            while offset < one.size {
                let (_, bytes) = part::one(&run, "part", &one.input, offset)?;
                offset += bytes.len() as u64;
                written += bytes.len() as u64;
                if bytes.is_empty() || offset > one.size {
                    return Err(format!("{} changed while it was read.", one.path));
                }
                file.write_all(&bytes).map_err(|e| e.to_string())?;
                if !progress(written) {
                    return Err("Stopped.".into());
                }
            }
            Ok(())
        };
        let made = (|| {
            if !self.is_folder() {
                let file = folder.create(&temp, None).map_err(|e| e.to_string())?;
                fill(&self.files[0], file)?;
                mark(&to.join(&temp));
            } else {
                folder.make(&temp).map_err(|e| e.to_string())?;
                // macOS reads the mark of a bundle on its folder.
                mark_folder(&to.join(&temp));
                // Only what this download made. Another one is a name that differs only in case.
                let mut folders = HashSet::new();
                for one in &self.files {
                    let mut at = folder.folder(&temp).map_err(|e| e.to_string())?;
                    let mut place = to.join(&temp);
                    let parts: Vec<&str> = one.path.split('/').skip(1).collect();
                    let (last, inner) = parts.split_last().expect("checked");
                    for name in inner {
                        place.push(name);
                        let why = |e: std::io::Error| format!("{}: {e}", one.path);
                        if !folders.contains(&place) {
                            at.make(name).map_err(why)?;
                            mark_folder(&place);
                            folders.insert(place.clone());
                        }
                        at = at.folder(name).map_err(why)?;
                    }
                    let file = at.create(last, None).map_err(|e| format!("{}: {e}", one.path))?;
                    fill(one, file)?;
                    mark(&place.join(last));
                }
            }
            // A taken name gets a number.
            for number in 1..1000 {
                let name = numbered(&self.name, number, self.is_folder());
                if folder.info(&name).is_err() {
                    folder.rename(&temp, &name, false).map_err(|e| e.to_string())?;
                    return Ok(name);
                }
            }
            Err("The name is taken.".into())
        })();
        if made.is_err() {
            // Neither follows a link. One of the two is what `temp` is.
            let _ = std::fs::remove_dir_all(to.join(&temp));
            let _ = folder.remove(&temp);
        }
        made
    }
}

fn numbered(name: &str, number: u32, folder: bool) -> String {
    if number == 1 {
        return name.into();
    }
    match name.rsplit_once('.').filter(|_| !folder) {
        Some((stem, end)) => format!("{stem} ({number}).{end}"),
        None => format!("{name} ({number})"),
    }
}

/// Marks what the download made as downloaded, so the system asks before it runs it. A file system without the
/// mark goes on.
#[cfg(target_os = "macos")]
fn mark(place: &Path) {
    use std::{ffi::CString, ffi::c_char, ffi::c_void, os::unix::ffi::OsStrExt};
    unsafe extern "C" {
        fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            at: u32,
            options: i32,
        ) -> i32;
    }
    const XATTR_NOFOLLOW: i32 = 1;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let value = format!("0081;{:x};sw8shop;", now.as_secs());
    let Ok(path) = CString::new(place.as_os_str().as_bytes()) else { return };
    let name = c"com.apple.quarantine".as_ptr();
    // SAFETY: the path and the name end with a zero and the value has the given length.
    unsafe { setxattr(path.as_ptr(), name, value.as_ptr().cast(), value.len(), 0, XATTR_NOFOLLOW) };
}

#[cfg(windows)]
fn mark(place: &Path) {
    let mut stream = place.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

#[cfg(not(any(target_os = "macos", windows)))]
fn mark(_: &Path) {}

/// Windows marks files only.
fn mark_folder(place: &Path) {
    if cfg!(not(windows)) {
        mark(place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn wanted(name: &str, files: &[(&str, u64)]) -> Wanted {
        let files =
            files.iter().map(|&(path, size)| One { input: Map::new(), path: path.into(), size }).collect();
        Wanted { name: name.into(), files }
    }

    /// Every file is `abcd`.
    fn four(_: &str, input: Value) -> Result<String, String> {
        let offset = input["offset"].as_u64().unwrap() as usize;
        let part = &b"abcd"[offset.min(4)..(offset + 3).min(4)];
        let data = base64::engine::general_purpose::STANDARD.encode(part);
        Ok(format!("{}\n{data}", serde_json::json!({ "size": 4, "next": offset + part.len() })))
    }

    #[test]
    fn a_download_makes_a_new_entry_and_leaves_nothing_when_it_fails() {
        for bad in ["a/../b", "a//b", "b/c", "a/c\\d", "a/c\u{202e}fdp.app"] {
            assert!(wanted("a", &[(bad, 4)]).check().is_err(), "{bad}");
        }
        assert!(wanted(".a", &[(".a", 4)]).check().is_err());
        let to = std::env::temp_dir().join(format!("sw8-{}", Uuid::new_v4()));
        let folder = wanted("a", &[("a/b/c", 4), ("a/d", 0)]);
        assert_eq!(folder.save(&to, four, |_| true).unwrap(), "a");
        assert_eq!(folder.save(&to, four, |_| true).unwrap(), "a (2)");
        assert_eq!(std::fs::read(to.join("a/b/c")).unwrap(), b"abcd");
        for size in [2, 5] {
            assert!(wanted("e.txt", &[("e.txt", size)]).save(&to, four, |_| true).is_err());
        }
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 2);
        std::fs::remove_dir_all(to).unwrap();
    }
}
