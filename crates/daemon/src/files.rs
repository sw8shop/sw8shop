//! The files of the message that the user has not sent. One on this computer is only a path. One of another
//! device is copied into the project, see `portable::files`, and stays there as long as its agent: the
//! conversation names it.

use crate::{Daemon, Result, internal, portable, read_frame};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use sw8_platform::Stream;
use sw8_protocol::{
    AgentId, ProjectId,
    client::{BoxFile, Error, ErrorCode, FileState, MOST_COPIED, MessageBox, Reply},
    frame::Kind,
};
use tokio::{io::AsyncWriteExt, sync::watch, time::Instant};
use uuid::Uuid;

pub const CUT_OFF: &str = "The copy was cut off.";
const PICTURES: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];
/// Between two looks of the clients at a copy that goes on.
const SHOW_EVERY: Duration = Duration::from_millis(300);

/// A copy into one file. The newest one wins, and it begins when the last one has let the file go.
#[derive(Default)]
pub struct Copying {
    newest: watch::Sender<()>,
    alone: tokio::sync::Mutex<()>,
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::InvalidRequest, message)
}

/// For a message: a file or a folder that is there.
pub fn check(path: &Path) -> Result<fs::Metadata> {
    if !path.is_absolute() || path.to_str().is_none_or(|path| path.contains(char::is_control)) {
        return Err(invalid(format!("{}: it must be a whole path of plain text", path.display())));
    }
    fs::metadata(path).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

/// The name comes from another device and must not lead out of its folder, also on Windows.
fn check_name(name: &str) -> Result<()> {
    let mut parts = Path::new(name).components();
    let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(only)), None) if only == name);
    match plain && !name.contains(|c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c)) {
        true => Ok(()),
        false => Err(invalid(format!("{name:?} cannot be the name of a file"))),
    }
}

/// Where a copy lies in this project, when `path` is of the place that the project had before, or of the
/// project that it is a copy of.
pub fn moved(files: &Path, path: &Path) -> Option<PathBuf> {
    // The other place can have been on another system.
    let mut parts = path.to_str()?.rsplit(['/', '\\']);
    let (name, file, agent) = (parts.next()?, parts.next()?, parts.next()?);
    if (parts.next()?, parts.next()?) != ("files", portable::FOLDER) {
        return None;
    }
    let ids = [agent, file].map(|id| id.parse::<Uuid>());
    let [Ok(agent), Ok(file)] = ids else { return None };
    check_name(name).ok()?;
    let here = files.join(agent.to_string()).join(file.to_string()).join(name);
    (here != path && here.is_file()).then_some(here)
}

impl Daemon {
    /// The files of a message that did not go through the box.
    pub async fn readable(&self, agent: AgentId, paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut readable = Vec::new();
        for path in paths {
            readable.push(self.as_jpeg(agent, Uuid::new_v4(), &path).await.unwrap_or(path));
        }
        Ok(readable)
    }

    /// A JPEG of a HEIC picture as the file `id`, because not every CLI can open HEIC. `None`: the file goes
    /// as it is.
    async fn as_jpeg(&self, agent: AgentId, id: Uuid, path: &Path) -> Option<PathBuf> {
        let ending = path.extension()?.to_str()?.to_ascii_lowercase();
        if !cfg!(target_os = "macos") || !["heic", "heif"].contains(&&ending[..]) || !path.is_file() {
            return None;
        }
        // `sips` would follow a link in the project, so it writes outside of it.
        let own = self.message_folder(agent);
        fs::create_dir_all(&own).ok()?;
        let new = own.join(format!("{}.jpg", Uuid::new_v4()));
        let mut sips = tokio::process::Command::new("/usr/bin/sips");
        sips.args(["-s", "format", "jpeg", "-s", "formatOptions", "90"]).arg(path).arg("--out").arg(&new);
        let done = sips.kill_on_drop(true).output().await.is_ok_and(|output| output.status.success());
        let keep = || {
            let name = format!("{}.jpg", path.file_stem()?.to_str()?);
            let (folder, at) = portable::file_folder(&self.root_of(agent).ok()?, agent, id).ok()?;
            let _ = folder.remove(&name);
            io::copy(&mut fs::File::open(&new).ok()?, &mut folder.create(&name, None).ok()?).ok()?;
            Some(at.join(name))
        };
        let kept = done.then(keep).flatten();
        let _ = fs::remove_file(new);
        kept
    }

    fn root_of(&self, agent: AgentId) -> Result<PathBuf> {
        Ok(self.project(self.agent(agent)?.agent.project)?.root)
    }

    /// Where the copy `id` is or will be.
    fn copy_of(&self, agent: AgentId, id: Uuid) -> Result<PathBuf> {
        let files = self.root_of(agent)?.join(portable::FOLDER).join("files");
        Ok(files.join(agent.to_string()).join(id.to_string()))
    }

    async fn message_box_of(&self, agent: AgentId) -> Result<MessageBox> {
        Ok(self.message_box(agent, self.agent(agent)?.agent.project, false).await)
    }

    async fn put_file(&self, agent: AgentId, file: BoxFile) -> Result<()> {
        self.change_box(agent, |held| {
            match held.files.iter_mut().find(|old| old.id == file.id) {
                Some(old) => *old = file,
                None => held.files.push(file),
            }
            Ok(())
        })
        .await
        .map(drop)
    }

    /// See `Request::FileAdd`.
    pub async fn add_file(&self, agent: AgentId, id: Uuid, path: PathBuf) -> Result<MessageBox> {
        check(&path)?;
        let path = self.as_jpeg(agent, id, &path).await.unwrap_or(path);
        let info = check(&path)?;
        let file = BoxFile {
            id,
            name: path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
            size: info.is_file().then_some(info.len()),
            folder: info.is_dir(),
            path,
            state: FileState::Ready,
            copied: 0,
            reason: None,
        };
        self.put_file(agent, file).await?;
        self.message_box_of(agent).await
    }

    /// See `Request::FileRemove`.
    pub async fn remove_file(&self, agent: AgentId, id: Uuid) -> Result<MessageBox> {
        let folder = self.copy_of(agent, id)?;
        let take = |held: &mut crate::message::Held| {
            let at = held.files.iter().position(|file| file.id == id);
            Ok(at.map(|at| held.files.remove(at)))
        };
        // One that is not in the box can be sent, and then its copy stays.
        if let Some(file) = self.change_box(agent, take).await?.0
            && file.path.starts_with(&folder)
        {
            let copying = self.messages.copies.lock().unwrap().remove(&id);
            if let Some(copying) = copying {
                copying.newest.send_replace(());
                drop(copying.alone.lock().await);
            }
            let _ = fs::remove_dir_all(folder);
        }
        self.message_box_of(agent).await
    }

    /// See `Request::FileCopy`. After this the file is ready.
    pub async fn copy_file(
        &self,
        stream: &mut Stream,
        agent: AgentId,
        id: Uuid,
        name: &str,
        size: u64,
    ) -> Result<()> {
        check_name(name)?;
        if size > MOST_COPIED {
            return Err(invalid(format!("{name} is too large. The limit is {} GB.", MOST_COPIED >> 30)));
        }
        let folder = self.copy_of(agent, id)?;
        let copying: Arc<Copying> = self.messages.copies.lock().unwrap().entry(id).or_default().clone();
        copying.newest.send_replace(());
        let mut newer = copying.newest.subscribe();
        let _alone = copying.alone.lock().await;
        let in_box = |id| {
            let boxes = self.messages.boxes.lock().unwrap();
            boxes.get(&agent).is_some_and(|held| held.files.iter().any(|file| file.id == id))
        };
        if folder.exists() && !in_box(id) {
            return Err(Error::new(ErrorCode::Conflict, "a message has this file already"));
        }
        let mut file = BoxFile {
            id,
            name: name.into(),
            size: Some(size),
            path: folder.join(name),
            folder: false,
            state: FileState::Copying,
            copied: 0,
            reason: None,
        };
        self.put_file(agent, file.clone()).await?;
        let copied = tokio::select! {
            copied = async {
                self.receive(stream, agent, &file).await?;
                Ok::<_, Error>(self.as_jpeg(agent, id, &file.path).await)
            } => Some(copied),
            _ = newer.changed() => None,
        };
        let Some(copied) = copied else {
            return Err(Error::new(ErrorCode::Conflict, "this copy was stopped"));
        };
        (file.state, file.reason) = match &copied {
            Ok(_) => (FileState::Ready, None),
            Err(e) => (FileState::Failed, Some(e.message.clone())),
        };
        match &copied {
            Ok(Some(jpeg)) => {
                let _ = fs::remove_file(&file.path);
                file.name = jpeg.file_name().unwrap_or_default().to_string_lossy().into_owned();
                file.size = fs::metadata(jpeg).ok().map(|info| info.len());
                file.path = jpeg.clone();
            }
            Ok(None) => {}
            Err(_) => drop(fs::remove_dir_all(&folder)),
        }
        self.change_box(agent, |held| {
            // The user can have removed it at this moment.
            if let Some(old) = held.files.iter_mut().find(|old| old.id == id) {
                *old = file;
            }
            Ok(())
        })
        .await?;
        copied.map(drop)
    }

    async fn receive(&self, stream: &mut Stream, agent: AgentId, file: &BoxFile) -> Result<()> {
        let at = |e: io::Error| Error::new(ErrorCode::Internal, format!("It cannot be copied: {e}"));
        let cut_off = |_| Error::new(ErrorCode::Internal, CUT_OFF);
        let _ = fs::remove_dir_all(self.copy_of(agent, file.id)?);
        let (folder, _) = portable::file_folder(&self.root_of(agent)?, agent, file.id)?;
        let mut to = tokio::fs::File::from_std(folder.create(&file.name, None).map_err(at)?);
        crate::reply(stream, Reply::Done).await.map_err(cut_off)?;
        let (size, mut copied, mut shown) = (file.size.unwrap_or_default(), 0, Instant::now());
        while copied < size {
            let frame = read_frame(stream).await.map_err(cut_off)?;
            let frame = frame.ok_or_else(|| Error::new(ErrorCode::Internal, CUT_OFF))?;
            copied += frame.payload.len() as u64;
            if frame.kind != Kind::Bytes || copied > size {
                return Err(invalid("The other device sent something else than the file."));
            }
            to.write_all(&frame.payload).await.map_err(at)?;
            if shown.elapsed() >= SHOW_EVERY {
                shown = Instant::now();
                if let Some(held) = self.messages.boxes.lock().unwrap().get_mut(&agent)
                    && let Some(old) = held.files.iter_mut().find(|old| old.id == file.id)
                {
                    old.copied = copied;
                }
                self.wake_chat(agent).await;
            }
        }
        to.flush().await.map_err(at)
    }

    /// The paths of files that go with a message.
    pub fn ready_files(&self, agent: AgentId, ids: &[Uuid]) -> Result<Vec<PathBuf>> {
        let boxes = self.messages.boxes.lock().unwrap();
        let files = boxes.get(&agent).map(|held| &held.files[..]).unwrap_or_default();
        let path = |id: &Uuid| {
            let file = files.iter().find(|file| file.id == *id);
            let file =
                file.ok_or_else(|| Error::new(ErrorCode::NotFound, "a file of the message is gone"))?;
            match file.state {
                FileState::Ready => Ok(file.path.clone()),
                _ => Err(Error::new(ErrorCode::NotReady, format!("{} is not copied yet", file.name))),
            }
        };
        ids.iter().map(path).collect()
    }

    /// Their message is on its way.
    pub async fn sent_files(&self, agent: AgentId, ids: &[Uuid]) -> Result<()> {
        self.messages.copies.lock().unwrap().retain(|id, _| !ids.contains(id));
        let change = |held: &mut crate::message::Held| {
            held.files.retain(|file| !ids.contains(&file.id));
            Ok(())
        };
        self.change_box(agent, change).await.map(drop)
    }

    pub fn has_file(&self, agent: AgentId, path: &Path) -> bool {
        let boxes = self.messages.boxes.lock().unwrap();
        boxes.get(&agent).is_some_and(|held| held.files.iter().any(|file| file.path == path))
    }

    /// The picture at `path`, if it is really inside the project: an agent can name one in its text.
    pub fn picture(&self, agent: AgentId, path: &Path) -> Result<Option<PathBuf>> {
        let picture = |path: &Path| {
            let ending = path.extension().and_then(|ending| ending.to_str()).map(str::to_ascii_lowercase);
            ending.is_some_and(|ending| PICTURES.contains(&&ending[..]))
        };
        if !picture(path) {
            return Ok(None);
        }
        let agent = self.agent(agent)?.agent;
        let root = fs::canonicalize(self.project(agent.project)?.root);
        let file = fs::canonicalize(self.start_folder(&agent)?.join(path));
        // A link with the ending of a picture can lead to any file.
        Ok(file.ok().filter(|file| picture(file) && root.is_ok_and(|root| file.starts_with(root))))
    }

    /// Files that an agent sends must really be inside its project.
    pub fn check_inside(&self, project: ProjectId, paths: &[PathBuf]) -> Result<()> {
        let root = fs::canonicalize(self.project(project)?.root).map_err(internal)?;
        for path in paths {
            check(path)?;
            if !fs::canonicalize(path).is_ok_and(|real| real.starts_with(&root)) {
                let path = path.display();
                return Err(invalid(format!(
                    "{path} is outside the project: name the path in the text instead"
                )));
            }
        }
        Ok(())
    }

    /// The agent is gone.
    pub fn forget_files(&self, project: ProjectId, agent: AgentId) {
        if let Ok(project) = self.project(project) {
            let files = project.root.join(portable::FOLDER).join("files");
            let _ = fs::remove_dir_all(files.join(agent.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_found_after_its_project_moved() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let (agent, file) = (Uuid::new_v4(), Uuid::new_v4());
        let files = root.join("files");
        let here = files.join(agent.to_string()).join(file.to_string()).join("a b.png");
        fs::create_dir_all(here.parent().unwrap()).unwrap();
        fs::write(&here, "").unwrap();
        let old = |name: &str| PathBuf::from(format!(r"C:\old\.sw8shop\files\{agent}\{file}\{name}"));
        assert_eq!(moved(&files, &old("a b.png")), Some(here.clone()));
        assert_eq!(moved(&files, &old("gone.png")), None);
        assert_eq!(moved(&files, Path::new("/old/a b.png")), None);
        fs::remove_dir_all(root).unwrap();
        assert!(check_name("a.png").is_ok());
        assert!(["", ".", "..", "a/b", r"a\b", "a/", "a\nb"].iter().all(|name| check_name(name).is_err()));
    }
}
