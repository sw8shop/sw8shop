//! The conversations that the CLIs keep outside sw8shop, and their way into a project. An addon reads and
//! copies them, and the first start of an agent forks the copy, as in a project that is a copy.

use crate::{Daemon, Result, internal, package::Release, portable};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use sw8_contract::agent::{History, Import, Imported, Kept};
use sw8_protocol::client::{Conversation, Error, ErrorCode, ProviderConversations};

/// A conversation can have hundreds of megabytes.
const LONGEST_IMPORT: Duration = Duration::from_secs(120);

impl Daemon {
    pub async fn conversations(&self, folder: &Path) -> Result<Vec<ProviderConversations>> {
        let root = Daemon::folder_at(folder)?;
        let mut all = vec![];
        for release in self.offered().iter().filter(|r| r.manifest.agent.as_ref().is_some_and(|a| a.history))
        {
            let ask = History { contract: 1, folder: root.clone() };
            let kept = self.ask_alone(release, &["history"], &ask, crate::action::LONGEST_RUN).await;
            let kept = kept.and_then(|answer| serde_json::from_value::<Kept>(answer).map_err(internal));
            let (conversations, problem) = match kept {
                Ok(kept) => (kept.conversations, None),
                Err(e) => (vec![], Some(e.message)),
            };
            all.push(ProviderConversations {
                provider: release.manifest.id.clone(),
                name: release.manifest.name.clone(),
                conversations: conversations.into_iter().filter_map(|c| checked(c, &root)).collect(),
                problem,
            });
        }
        Ok(all)
    }

    /// Copies the conversation into the data of the project in `root`, which can still be without its
    /// `project.json`.
    pub async fn import(&self, release: &Arc<Release>, root: &Path, id: &str) -> Result<Conversation> {
        let refused = |text: String| Error::new(ErrorCode::ConversationFailed, text);
        let name = &release.manifest.name;
        if !release.manifest.agent.as_ref().is_some_and(|agent| agent.history) {
            return Err(refused(format!("{name} cannot continue a conversation from outside sw8shop")));
        }
        // It becomes the name of a file.
        if !portable::is_session_id(id) {
            return Err(refused(format!("{id:?} is not the id of a conversation")));
        }
        let data = portable::data(root, &release.manifest.id)?;
        let ask = Import { contract: 1, folder: root.into(), session: id.into(), data };
        let answer = self.ask_alone(release, &["import"], &ask, LONGEST_IMPORT).await?;
        let Imported { conversation } = serde_json::from_value(answer).map_err(internal)?;
        checked(conversation, root)
            .filter(|c| c.id == id)
            .ok_or_else(|| refused(format!("{name} imported another conversation than {id}")))
    }
}

/// `None`: it cannot be one of this folder. An agent starts where its conversation began, and in the
/// project's folder if that one is gone.
fn checked(mut found: Conversation, root: &Path) -> Option<Conversation> {
    let folder = sw8_platform::canonical(&found.folder).ok().filter(|folder| folder.is_dir());
    found.folder = match folder {
        Some(folder) => folder.starts_with(root).then_some(folder)?,
        None => root.into(),
    };
    // Terminals show it.
    found.title = found.title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let shown = |text: &String| !text.contains(char::is_control);
    (found.model, found.effort) = (found.model.filter(shown), found.effort.filter(shown));
    portable::is_session_id(&found.id).then_some(found)
}

/// As `AgentSettings::folder` has it.
pub fn inside(root: &Path, folder: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = folder.strip_prefix(root).ok()?.iter().map(|part| part.to_str()).collect();
    parts.map(|parts| parts.join("/")).filter(|folder| !folder.is_empty())
}

/// Text that a creation adds to files of the user, and folders that it makes. A drop takes all of it back.
#[derive(Default)]
pub struct Undo(Vec<(PathBuf, Option<Vec<u8>>)>);

impl Undo {
    /// `path` is a real path: a rename would replace a link.
    pub fn write(&mut self, path: &Path, text: &str) -> io::Result<()> {
        let before = match fs::read(path) {
            Ok(before) => Some(before),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        replace(path, text.as_bytes())?;
        self.0.push((path.into(), before));
        Ok(())
    }

    /// `root` is a real path. A link on the way to `inner` could lead out of it.
    pub fn folders(&mut self, root: &Path, inner: &str) -> io::Result<()> {
        let path = root.join(inner);
        let missing: Vec<_> = path.ancestors().take_while(|folder| !folder.exists()).collect();
        let there = path.ancestors().nth(missing.len()).unwrap_or(root);
        if !sw8_platform::canonical(there)?.starts_with(root) {
            return Err(io::Error::other("a link leads out of the project"));
        }
        for folder in missing.into_iter().rev() {
            fs::create_dir(folder)?;
            self.0.push((folder.into(), None));
        }
        Ok(())
    }

    pub fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Undo {
    fn drop(&mut self) {
        for (path, before) in self.0.drain(..).rev() {
            let back = match before {
                Some(text) => replace(&path, &text),
                None if path.is_dir() => fs::remove_dir(&path),
                None => fs::remove_file(&path),
            };
            if let Err(e) = back {
                eprintln!("{} does not go back: {e}", path.display());
            }
        }
    }
}

/// All or nothing, also after a crash: the file is the user's.
fn replace(path: &Path, text: &[u8]) -> io::Result<()> {
    let new = path.with_file_name(format!(".sw8shop-new-{}", uuid::Uuid::new_v4()));
    let write = || {
        fs::write(&new, text)?;
        if let Ok(old) = fs::metadata(path) {
            fs::set_permissions(&new, old.permissions())?;
        }
        fs::rename(&new, path)
    };
    write().inspect_err(|_| drop(fs::remove_file(&new)))
}
