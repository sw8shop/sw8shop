use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use sw8_platform::Private;
use uuid::Uuid;

/// The id of this sw8shop instance, see `Home::instance_id`. The first call creates `file`; its
/// folder must exist.
///
/// A file with other content is an error and not replaced: a new id would make this computer a
/// stranger for everybody who knows it.
pub fn local_id(file: &Path) -> io::Result<Uuid> {
    match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        text => {
            return text?.trim().parse().map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("no id in {}: {e}", file.display()))
            });
        }
    }
    let id = Uuid::new_v4();
    let new = file.with_extension(format!("{id}.new"));
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .open(&new)
        .and_then(|mut f| writeln!(f, "{id}").and_then(|()| f.sync_all()))
        // Unlike a rename, a link never replaces the id of a process that was faster.
        .and_then(|()| fs::hard_link(&new, file));
    let _ = fs::remove_file(&new);
    match written {
        Ok(()) => Ok(id),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => local_id(file),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn the_id_stays_the_same() {
        let dir = std::env::temp_dir().join(format!("sw8-id-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("instance-id");
        // Several first starts at once agree.
        let ids: Vec<Uuid> = thread::scope(|s| {
            let all: Vec<_> = (0..16).map(|_| s.spawn(|| local_id(&file).unwrap())).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(ids.iter().all(|id| *id == ids[0]));
        assert_eq!(local_id(&file).unwrap(), ids[0]);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        fs::write(&file, "broken").unwrap();
        assert!(local_id(&file).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "broken");
        fs::remove_dir_all(&dir).unwrap();
    }
}
