//! Releases of addon packages on this computer. Each one has a managed copy in
//! `Home::packages()/<digest>`, and the database keeps which content a version has. Nothing in here
//! runs anything from a package.

use crate::{Catalog, Result, db::Db, internal, speech::TAKES_CALLS};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, DirBuilder, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use sw8_platform::Private;
use sw8_protocol::{
    Home,
    client::{AddonAction, AddonPackage, AddonUi, Control, Error, ErrorCode, Publisher},
};
use uuid::Uuid;

const MANIFEST: &str = "sw8shop-addon.toml";
/// The newest `manifest_version` that this sw8shop serves. A package names the oldest one that it needs, so
/// that an earlier sw8shop refuses it before it installs it and keeps the release it has.
const MANIFEST_VERSION: i64 = sw8_contract::VERSION;
/// The first one with the verb `read`, see `sw8_contract::agent::Read`.
const READS: i64 = 11;
/// The first one with `compact` and `auto_compact`.
const COMPACTS: i64 = 17;
/// The first one with `send_now`, `search` and `usage`.
const SEARCHES: i64 = 18;
/// The first one with `computer = true` for an action.
const FOR_A_COMPUTER: i64 = 11;
/// The first one with `attention`, and with `asks = true` for an action.
const ATTENTION: i64 = 15;
/// The most bytes of the manifest and of `ui/mod.json`, which are read whole into memory.
const SMALL_FILE: u64 = 64 << 10;
/// `AddonUi` carries the panel's code in one frame of 16 MiB, where JSON can make it several times longer.
const MOST_SOURCE: u64 = 1 << 20;
const PANEL: &str = "ui/mod.json";
const SCRIPT: &str = "ui/main.js";
/// An addon id is a folder name, and macOS takes at most 255 bytes for one.
const LONGEST_ID: usize = 255;
/// Against a wrong folder, such as a home, that would fill the disk. A package of real size is far below.
const MOST_FILES: usize = 10_000;
pub(crate) const MOST_BYTES: u64 = 256 << 20;
/// The start of a name that no id can have: a copy that is not complete.
const STAGING: &str = ".new-";
/// The source of every release in the database: how a package came, never who published it. Only the
/// signed list makes a release official, see `official`.
const LOCAL: &str = "local";

// Strict on purpose: a wrong name of a field is an error now, and it can get a meaning later.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `Format` has checked it.
    #[serde(default = "first")]
    pub manifest_version: i64,
    pub id: String,
    pub name: String,
    pub version: String,
    /// What it is good for, so that a planner can propose it.
    pub description: Option<String>,
    #[serde(default)]
    actions: Vec<Action>,
    /// With it the addon can be the provider of agents.
    pub agent: Option<Adapter>,
    /// With it the addon has a page for this computer, without a project.
    pub setup: Option<Setup>,
    /// With it the addon turns speech into text, see `sw8_contract::dictation`. Needs version 9.
    pub dictation: Option<Speech>,
    /// What `sw8shop addon ls` tells the agents of a project that uses it.
    pub guide: Option<String>,
    /// Its actions read and print JSON, keep a value in the daemon's RAM and can ask the user.
    #[serde(default)]
    pub memory: bool,
    /// The action that says what waits for the user in the panel, see `sw8_contract::action::Attention`.
    pub attention: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub title: String,
    pub command: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Speech {
    pub command: Vec<String>,
    /// A sentence about where the sound of a call goes: with it the addon gives agents a voice, see
    /// `sw8_contract::voice`. Needs version 11.
    pub calls: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub command: Vec<String>,
    /// It can propose projects.
    #[serde(default)]
    pub plan: bool,
    /// It lists and imports the conversations that its CLI keeps outside sw8shop. Needs version 9.
    #[serde(default)]
    pub history: bool,
    /// It gives the chat of an agent that does not run, see `sw8_contract::agent::Read`. Needs version 11.
    #[serde(default)]
    pub read: bool,
    /// It checks and installs the version of its CLI, see `sw8_contract::agent::Update`. Needs version 10.
    #[serde(default)]
    pub update: bool,
    /// It compacts a conversation, see `sw8_contract::chat::ChatIn::Compact`. Needs version 17.
    #[serde(default)]
    pub compact: bool,
    /// Its `compact` takes instructions about what to keep. Needs version 17.
    #[serde(default)]
    pub compact_text: bool,
    /// It takes a limit for the CLI's own compaction, see `sw8_contract::agent::Agent::auto_compact`. Needs
    /// version 17.
    #[serde(default)]
    pub auto_compact: bool,
    /// A start with `fork` copies a conversation that another agent goes on with. Needs version 17.
    #[serde(default)]
    pub clone: bool,
    /// An interrupt can keep the messages that wait, see `sw8_contract::chat::ChatIn::Interrupt`. Needs
    /// version 18.
    #[serde(default)]
    pub send_now: bool,
    /// It searches conversations, see `sw8_contract::search`. Needs version 18.
    #[serde(default)]
    pub search: bool,
    /// It tells the usage of the account without an agent, see `sw8_contract::agent::UsageAsk`. Needs
    /// version 18.
    #[serde(default)]
    pub usage: bool,
    /// The user can call its agents, see `sw8_contract::chat::ChatIn::CallStart`: a sentence about where the
    /// sound goes. Needs version 10.
    pub calls: Option<String>,
    #[serde(default)]
    pub controls: Vec<Control>,
    pub chat: Option<ChatMode>,
}

/// How the terminal of an agent relates to its chat, see `sw8_contract::chat`.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ChatMode {
    Alone,
    Beside,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Action {
    id: String,
    title: String,
    pub command: Vec<String>,
    /// `false`: `sw8shop addon ls` leaves it out, for example one that only its panel runs.
    #[serde(default = "listed")]
    guide: bool,
    /// The CLI of an agent asks the user before it runs this. Needs version 15.
    #[serde(default)]
    pub asks: bool,
    /// It also runs while its project is off.
    #[serde(default)]
    pub off: bool,
    /// It can need up to 30 s and not only 10, for example to ask other computers, and has nothing to finish:
    /// it ends at once when its caller goes, its project goes off or its addon is removed.
    #[serde(default)]
    pub slow: bool,
    /// It also runs for this computer, without a project.
    #[serde(default)]
    pub computer: bool,
}

fn listed() -> bool {
    true
}

#[derive(Deserialize)]
struct Format {
    #[serde(default = "first")]
    manifest_version: i64,
}

fn first() -> i64 {
    1
}

impl Manifest {
    pub fn for_a_computer(&self) -> bool {
        self.actions.iter().any(|action| action.computer)
    }

    pub fn action(&self, action: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.id == action)
    }

    /// The id and title of each action that `sw8shop addon ls` shows the agents.
    pub fn guided(&self) -> Vec<(&str, &str)> {
        self.actions.iter().filter(|a| a.guide).map(|a| (&a.id[..], &a.title[..])).collect()
    }
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::InvalidRequest, message)
}

/// It is also a folder name, so there is no `/`, no leading dot and no difference only in case. A word
/// of a command never takes it for an option.
pub(crate) fn check_id(what: &str, id: &str) -> Result<()> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    match id.starts_with(allowed)
        && id.len() <= LONGEST_ID
        && id.chars().all(|c| allowed(c) || "-_.".contains(c))
    {
        true => Ok(()),
        false => Err(invalid(format!("{what} {id:?}: use a-z, 0-9, - _ and . after the first character"))),
    }
}

/// It is the label of a button, tab or row, so it is not empty. It is shown in terminals, where a control
/// character would act.
fn check_text(what: &str, text: &str) -> Result<()> {
    match text.trim().is_empty() || text.chars().any(char::is_control) {
        false => Ok(()),
        true => Err(invalid(format!("{what} {text:?}: it must be one line that is not empty"))),
    }
}

/// A file of a package. The path must lead to it without a link, so it is in the package.
pub fn inside(folder: &Path, file: &str) -> io::Result<PathBuf> {
    let path = sw8_platform::canonical(folder)?.join(file);
    match sw8_platform::canonical(&path)? == path && path.is_file() {
        true => Ok(path),
        false => Err(io::Error::other("it must be a file in the package, not a link")),
    }
}

fn read_text(folder: &Path, file: &str, limit: u64) -> Result<String> {
    let shown = folder.join(file);
    let read = || {
        let mut text = String::new();
        File::open(inside(folder, file)?)?.take(limit + 1).read_to_string(&mut text)?;
        match text.len() as u64 > limit {
            true => Err(io::Error::other(format!("it has more than {limit} bytes"))),
            false => Ok(text),
        }
    };
    read().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => {
            Error::new(ErrorCode::NotFound, format!("there is no {}", shown.display()))
        }
        _ => invalid(format!("{}: {e}", shown.display())),
    })
}

pub(crate) fn read(folder: &Path) -> Result<Manifest> {
    let text = read_text(folder, MANIFEST, SMALL_FILE)?;
    let at = |e: &dyn std::fmt::Display| invalid(format!("{}: {e}", folder.join(MANIFEST).display()));
    // First, because a later version can have fields that this one does not know.
    let Format { manifest_version } = toml::from_str(&text).map_err(|e| at(&e))?;
    if !(1..=MANIFEST_VERSION).contains(&manifest_version) {
        return Err(at(&format!(
            "this sw8shop knows manifest_version 1 to {MANIFEST_VERSION}, not {manifest_version}: update sw8shop"
        )));
    }
    let manifest: Manifest = toml::from_str(&text).map_err(|e| at(&e))?;
    check(&manifest, folder).map_err(|e| at(&e))?;
    Ok(manifest)
}

fn check(manifest: &Manifest, folder: &Path) -> Result<()> {
    check_id("id", &manifest.id)?;
    check_text("name", &manifest.name)?;
    check_text("version", &manifest.version)?;
    if let Err(e) = Version::parse(&manifest.version) {
        return Err(invalid(format!("version {:?}: {e}, use for example 1.4.0", manifest.version)));
    }
    if let Some(description) = &manifest.description {
        check_text("description", description)?;
    }
    let mut ids = HashSet::new();
    for Action { id, title, command, .. } in &manifest.actions {
        check_id("action id", id)?;
        check_text("action title", title)?;
        if !ids.insert(id) {
            return Err(invalid(format!("there are two actions {id:?}")));
        }
        check_command(&format!("action {id:?}"), command, folder)?;
    }
    if manifest.actions.iter().any(|action| action.asks) && manifest.manifest_version < ATTENTION {
        return Err(invalid(format!("asks = true needs manifest_version {ATTENTION}")));
    }
    if manifest.for_a_computer() {
        if manifest.manifest_version < FOR_A_COMPUTER {
            return Err(invalid(format!("computer = true needs manifest_version {FOR_A_COMPUTER}")));
        }
        if manifest.memory {
            return Err(invalid("computer = true does not go with memory, which belongs to a project"));
        }
    }
    if let Some(action) = &manifest.attention {
        if manifest.manifest_version < ATTENTION {
            return Err(invalid(format!("attention needs manifest_version {ATTENTION}")));
        }
        if !ids.contains(action) {
            return Err(invalid(format!("attention: there is no action {action:?}")));
        }
    }
    // Agents read it in their terminals.
    if let Some(guide) = &manifest.guide
        && guide.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(invalid("guide: it must be text without control characters"));
    }
    if let Some(Setup { title, command }) = &manifest.setup {
        check_text("setup title", title)?;
        check_command("setup", command, folder)?;
    }
    if let Some(Speech { command, calls }) = &manifest.dictation {
        check_command("dictation", command, folder)?;
        if calls.is_some() && manifest.manifest_version < TAKES_CALLS {
            return Err(invalid(format!("calls under [dictation] need manifest_version {TAKES_CALLS}")));
        }
    }
    if let Some(adapter) = &manifest.agent {
        let Adapter {
            command,
            controls,
            read,
            compact,
            compact_text,
            auto_compact,
            clone,
            send_now,
            search,
            usage,
            ..
        } = adapter;
        if (*send_now || *search || *usage) && manifest.manifest_version < SEARCHES {
            return Err(invalid(format!("send_now, search and usage need manifest_version {SEARCHES}")));
        }
        check_command("agent", command, folder)?;
        if (*compact || *compact_text || *auto_compact || *clone) && manifest.manifest_version < COMPACTS {
            return Err(invalid(format!("compact, auto_compact and clone need manifest_version {COMPACTS}")));
        }
        if *read && manifest.manifest_version < READS {
            return Err(invalid(format!("read = true needs manifest_version {READS}")));
        }
        let mut ids = HashSet::new();
        for Control { id, title, .. } in controls {
            check_id("control id", id)?;
            check_text("control title", title)?;
            if !ids.insert(id) {
                return Err(invalid(format!("there are two controls {id:?}")));
            }
        }
    }
    Ok(())
}

fn check_command(of: &str, command: &[String], folder: &Path) -> Result<()> {
    let wrong = |e: &dyn std::fmt::Display| invalid(format!("the command of {of}: {e}"));
    let program = command.first().filter(|p| !p.is_empty()).ok_or_else(|| wrong(&"it is empty"))?;
    if command.iter().any(|argument| argument.contains('\0')) {
        return Err(wrong(&"it has a NUL character"));
    }
    // A bare name is looked up in PATH when the action runs.
    if program.contains('/') {
        let plain = |part| matches!(part, Component::Normal(_) | Component::CurDir);
        if !Path::new(program).components().all(plain) {
            return Err(wrong(&format!("{program:?} must be a name or a path in the package, without ..")));
        }
        inside(folder, &program_file(program)).map_err(|e| wrong(&format!("{program:?}: {e}")))?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Panel {
    title: String,
}

/// The source is for the client. Nothing here looks into it.
fn ui(folder: &Path) -> Result<(String, String)> {
    Ok((title(folder)?, read_text(folder, SCRIPT, MOST_SOURCE)?))
}

fn title(folder: &Path) -> Result<String> {
    let text = read_text(folder, PANEL, SMALL_FILE)?;
    let Panel { title } = serde_json::from_str(&text).map_err(|e| invalid(format!("ui/mod.json: {e}")))?;
    check_text("ui/mod.json: title", &title)?;
    Ok(title)
}

/// The content of a package. It never changes, so a running action keeps its files while a newer
/// release arrives.
#[derive(Debug)]
pub struct Release {
    pub manifest: Manifest,
    pub digest: String,
    pub folder: PathBuf,
    entries: Entries,
}

/// The SHA-256 of the files that a click uses, so that it does not need the whole release.
type Entries = BTreeMap<String, String>;

fn entries(folder: &Path, manifest: &Manifest) -> io::Result<Entries> {
    let commands = manifest.actions.iter().map(|a| &a.command);
    let commands = commands.chain(manifest.agent.iter().map(|a| &a.command));
    let commands = commands.chain(manifest.setup.iter().map(|s| &s.command));
    let commands = commands.chain(manifest.dictation.iter().map(|d| &d.command));
    let programs = commands.map(|command| &command[0]).filter(|p| p.contains('/')).map(|p| program_file(p));
    let panel = [PANEL, SCRIPT].into_iter().filter(|_| folder.join("ui").exists());
    let all = programs.chain(panel.chain([MANIFEST]).map(String::from));
    all.map(|file| {
        let hash = hash_file(&inside(folder, &file)?)?;
        Ok((file, hash))
    })
    .collect()
}

/// The file of a program that the manifest names: on Windows its name ends with `.exe`.
fn program_file(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

impl Release {
    /// Reads everything.
    fn is_intact(&self) -> bool {
        digest(&self.folder).is_ok_and(|now| now == self.digest)
    }

    /// The program of an action, with its path if it is in the package.
    pub fn program(&self, name: &str) -> Result<Option<PathBuf>> {
        if !name.contains('/') {
            self.check(&[MANIFEST])?;
            return Ok(None);
        }
        let file = program_file(name);
        self.check(&[MANIFEST, &file])?;
        inside(&self.folder, &file).map(Some).map_err(internal)
    }

    /// These files are still those of the release.
    fn check(&self, files: &[&str]) -> Result<()> {
        for file in files {
            let now = inside(&self.folder, file).and_then(|path| hash_file(&path)).ok();
            if now.as_ref() != self.entries.get(*file) {
                let Manifest { id, version, .. } = &self.manifest;
                return Err(Error::new(
                    ErrorCode::NotFound,
                    format!("{}: {file} changed", lost(id, version)),
                ));
            }
        }
        Ok(())
    }

    pub fn info(&self) -> AddonPackage {
        let action = |a: &Action| AddonAction { id: a.id.clone(), title: a.title.clone() };
        AddonPackage {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            actions: self.manifest.actions.iter().map(action).collect(),
            release: self.digest.clone(),
            // See `Catalog::describe`.
            publisher: Publisher::ThirdParty,
            releases: vec![],
            agents: self.manifest.agent.is_some(),
            plans: self.manifest.agent.as_ref().is_some_and(|agent| agent.plan),
            description: self.manifest.description.clone(),
            setup: self.manifest.setup.as_ref().map(|setup| setup.title.clone()),
            computer: self.page().filter(|_| self.manifest.for_a_computer()),
            withdrawn: false,
        }
    }

    /// The title of its panel, without reading its code.
    pub fn page(&self) -> Option<String> {
        if !self.entries.contains_key(SCRIPT) {
            return None;
        }
        self.check(&[PANEL]).and_then(|()| title(&self.folder)).ok()
    }

    pub fn ui(&self) -> Result<AddonUi> {
        if !self.entries.contains_key(SCRIPT) {
            let message = format!("the addon {:?} has no panel", self.manifest.id);
            return Err(Error::new(ErrorCode::NotFound, message));
        }
        self.check(&[MANIFEST, PANEL, SCRIPT])?;
        let (title, source) = ui(&self.folder)?;
        let (version, release) = (self.manifest.version.clone(), self.digest.clone());
        let slow = self.manifest.actions.iter().filter(|action| action.slow);
        let slow = slow.map(|action| action.id.clone()).collect();
        Ok(AddonUi { title, source, version, release, slow })
    }
}

/// What a person can do about a release that is not what it was.
pub fn lost(id: &str, version: &str) -> String {
    format!("release {version} of {id:?} is damaged or its files are gone, install the same content again")
}

/// Identifies the content of a package: names with `/` between folders, files, and which of them are
/// programs. Databases and signed releases have it, so this must not change.
pub fn digest(folder: &Path) -> io::Result<String> {
    fn add(hash: &mut Sha256, folder: &Path, inner: &str) -> io::Result<()> {
        let mut entries = fs::read_dir(folder.join(inner))?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let file = entry.file_name();
            let file =
                file.to_str().ok_or_else(|| io::Error::other(format!("{file:?}: the name is not UTF-8")))?;
            let name = if inner.is_empty() { file.to_owned() } else { format!("{inner}/{file}") };
            let info = fs::symlink_metadata(entry.path())?;
            let kind = match (info.is_dir(), info.is_file(), sw8_platform::runs(&info, &entry.path())) {
                (true, ..) => b"d",
                (_, true, false) => b"f",
                (_, true, true) => b"x",
                _ => return Err(io::Error::other(format!("{name}: not a file or folder"))),
            };
            let length = if info.is_dir() { 0 } else { info.len() };
            hash.update(kind);
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            hash.update(length.to_le_bytes());
            if info.is_dir() {
                add(hash, folder, &name)?;
            } else if io::copy(&mut File::open(entry.path())?, hash)? != length {
                return Err(io::Error::other(format!("{name}: it changed")));
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new_with_prefix("sw8shop package 1\n");
    add(&mut hash, folder, "")?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn unfinished(home: &Home) -> PathBuf {
    home.packages().join(format!("{STAGING}{}", Uuid::new_v4()))
}

/// A copy that is not complete. It removes itself, also after an error.
pub struct Staged {
    folder: PathBuf,
    pub manifest: Manifest,
    pub digest: String,
    entries: Entries,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

impl Staged {
    /// Copies and checks the package in `source`. This can take long. `wanted`: refuses any other addon.
    pub fn copy(home: &Home, source: &Path, wanted: Option<&str>) -> Result<Staged> {
        if !source.is_absolute() {
            return Err(invalid("the path must be absolute"));
        }
        // First, so a wrong folder is refused before any copy.
        let manifest = read(source)?;
        let check = |Manifest { id, .. }: &Manifest| match wanted.is_none_or(|wanted| wanted == id) {
            true => Ok(()),
            false => Err(invalid(format!("this folder has {id}, not {}", wanted.unwrap_or_default()))),
        };
        check(&manifest)?;
        let failed = |e: io::Error| invalid(format!("{}: {e}", source.display()));
        let source = source.canonicalize().map_err(failed)?;
        if home.packages().canonicalize().map_err(internal)?.starts_with(&source) {
            return Err(invalid(format!("{} contains the data of sw8shop", source.display())));
        }
        let mut staged =
            Staged { folder: unfinished(home), manifest, digest: String::new(), entries: Entries::new() };
        copy(&source, &staged.folder, &mut Room { files: MOST_FILES, bytes: MOST_BYTES }).map_err(failed)?;
        // The source can have changed meanwhile. Only the copy counts.
        staged.manifest = read(&staged.folder)?;
        check(&staged.manifest)?;
        if staged.folder.join("ui").exists() {
            ui(&staged.folder)?;
        }
        staged.digest = digest(&staged.folder).map_err(internal)?;
        staged.entries = entries(&staged.folder, &staged.manifest).map_err(internal)?;
        Ok(staged)
    }

    /// Makes it an installed release. The catalog must be the one of the daemon, so two installs
    /// cannot happen at the same time. After a crash the release is there completely or not at all.
    /// `intact`: what the catalog has needs no repair.
    pub fn install(self, home: &Home, catalog: &mut Catalog, db: &Db, intact: bool) -> Result<AddonPackage> {
        let Manifest { id, version, .. } = &self.manifest;
        let known = db.release_digest(LOCAL, id, version).map_err(internal)?;
        if known.as_ref().is_some_and(|digest| *digest != self.digest) {
            return Err(invalid(format!(
                "release {version} of {id:?} is already known with other content, give this one another version"
            )));
        }
        if let (true, Some(installed)) = (intact, catalog.version(id, version)) {
            return Ok(catalog.describe(&installed));
        }
        if let Some(newer) = catalog.newer(id, version) {
            return Err(invalid(format!("{id} {newer} is installed here, which is newer than {version}")));
        }
        let folder = home.packages().join(&self.digest);
        if folder.exists() {
            // It is damaged. An action can still run in it, so only the next daemon removes it.
            fs::rename(&folder, unfinished(home)).map_err(internal)?;
        }
        fs::rename(&self.folder, &folder).map_err(internal)?;
        if let Err(e) = db.add_release(LOCAL, id, version, &self.digest) {
            // Back to the place that gets removed.
            let _ = fs::rename(&folder, &self.folder);
            return Err(internal(e));
        }
        let release = Release {
            manifest: self.manifest.clone(),
            digest: self.digest.clone(),
            folder,
            entries: self.entries.clone(),
        };
        catalog.register_release(release);
        let installed = catalog.release(id).map_err(internal)?;
        Ok(catalog.describe(&installed))
    }
}

struct Room {
    files: usize,
    bytes: u64,
}

fn copy(from: &Path, to: &Path, room: &mut Room) -> io::Result<()> {
    DirBuilder::new().private().create(to)?;
    for entry in fs::read_dir(from)? {
        let (from, to) = {
            let entry = entry?;
            (entry.path(), to.join(entry.file_name()))
        };
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", from.display()));
        let info = fs::symlink_metadata(&from).map_err(named)?;
        room.files = room.files.checked_sub(1).ok_or_else(|| io::Error::other("it has too many files"))?;
        if info.is_dir() {
            copy(&from, &to, room)?;
        } else if info.is_file() {
            room.bytes =
                room.bytes.checked_sub(info.len()).ok_or_else(|| io::Error::other("it is too large"))?;
            fs::copy(&from, &to).map_err(named)?;
            sw8_platform::copy_rights(&info, &to)?;
        } else {
            // A link can leave the package, and to open a pipe can block.
            return Err(named(io::Error::other("only files and folders can be in a package")));
        }
    }
    Ok(())
}

/// Registers what is installed. A release that cannot be used is left out and left alone.
pub fn load(home: &Home, catalog: &mut Catalog, db: &Db) -> io::Result<()> {
    catalog.official = crate::official::kept(home);
    for entry in fs::read_dir(home.packages())? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(STAGING) {
            // A daemon died during an install.
            let _ = fs::remove_dir_all(entry.path());
            continue;
        }
        let usable = installed(entry.path(), &name, db).map(|release| catalog.register_release(release));
        if let Err(e) = usable {
            eprintln!("addon package {} is not available: {e}", entry.path().display());
        }
    }
    catalog.lose(db.releases(LOCAL).map_err(io::Error::other)?);
    for id in catalog.ids() {
        prune(catalog, db, &id);
    }
    Ok(())
}

/// Only what still has the content that its folder name and the database say.
/// It reads every file, at each start of the daemon.
fn installed(folder: PathBuf, name: &str, db: &Db) -> Result<Release> {
    let manifest = read(&folder)?;
    let Manifest { id, version, .. } = &manifest;
    let known = db.release_digest(LOCAL, id, version).map_err(internal)?;
    let digest = digest(&folder).map_err(internal)?;
    if digest != name || known.as_ref().is_some_and(|known| *known != digest) {
        return Err(invalid("its content changed"));
    }
    if known.is_none() {
        db.add_release(LOCAL, id, version, &digest).map_err(internal)?;
    }
    let entries = entries(&folder, &manifest).map_err(internal)?;
    Ok(Release { manifest, digest, folder, entries })
}

impl crate::Daemon {
    /// `Some`: this release is installed and needs no repair.
    pub(crate) async fn intact(&self, id: &str, version: &str) -> Result<Option<Arc<Release>>> {
        let Some(release) = self.catalog.lock().unwrap().version(id, version) else { return Ok(None) };
        let checked = release.clone();
        let intact = tokio::task::spawn_blocking(move || checked.is_intact()).await.map_err(internal)?;
        Ok(intact.then_some(release))
    }

    /// Its content is not in the signed lists, and this version of it is new here. `install` refuses another
    /// content of a known version.
    pub(crate) fn is_foreign(&self, staged: &Staged) -> Result<bool> {
        let Manifest { id, version, .. } = &staged.manifest;
        if self.catalog.lock().unwrap().official.contains(&(id.clone(), staged.digest.clone())) {
            return Ok(false);
        }
        let known = self.db.lock().unwrap().release_digest(LOCAL, id, version).map_err(internal)?;
        Ok(known.is_none())
    }

    /// Then the older releases of the addon go, unless something runs from them.
    pub(crate) async fn install(&self, staged: Staged) -> Result<AddonPackage> {
        let (id, version) = (staged.manifest.id.clone(), staged.manifest.version.clone());
        let intact = self.intact(&id, &version).await?.is_some();
        let mut catalog = self.catalog.lock().unwrap();
        let db = self.db.lock().unwrap();
        staged.install(&self.home, &mut catalog, &db, intact)?;
        prune(&mut catalog, &db, &id);
        let installed = catalog.release(&id).map_err(internal)?;
        Ok(catalog.describe(&installed))
    }

    /// Before the official release of `id` comes in the place of the user's own.
    pub(crate) fn drop_own(&self, id: &str) -> Result<()> {
        let (gone, lost) = self.catalog.lock().unwrap().take_own(id).ok_or_else(|| {
            let message = format!("your own build of {id} still runs, stop the agents and calls that use it");
            Error::new(ErrorCode::StillRunning, message)
        })?;
        let db = self.db.lock().unwrap();
        for version in gone.iter().map(|r| &r.manifest.version).chain(&lost) {
            db.forget_release(LOCAL, id, version).map_err(internal)?;
        }
        for release in gone {
            fs::remove_dir_all(&release.folder).map_err(|e| crate::at(&release.folder, e))?;
        }
        Ok(())
    }

    /// A project here names the addon.
    pub(crate) fn uses(&self, id: &str) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let all = db.projects().map_err(internal)?;
        Ok(all.iter().any(|p| db.settings(p).is_ok_and(|s| s.addons.contains(id))))
    }

    /// See `AddonUninstall`.
    pub(crate) fn uninstall_addon(&self, id: &str) -> Result<()> {
        let invalid = |text: String| Error::new(ErrorCode::InvalidRequest, text);
        let users = self.projects_with(id)?;
        if !users.is_empty() {
            let users = users.into_iter().map(|p| p.name).collect::<Vec<_>>().join(", ");
            return Err(invalid(format!(
                "{id} is an addon of: {users}. To take it out there too, which stops its agents and ends its \
                 calls: sw8shop addon uninstall {id} --everywhere"
            )));
        }
        let (gone, lost) = {
            let mut catalog = self.catalog.lock().unwrap();
            catalog.find(id).map_err(|e| Error::new(ErrorCode::NotFound, e))?;
            let taken = catalog.uninstall(id);
            taken
                .ok_or_else(|| Error::new(ErrorCode::StillRunning, format!("something of {id} still runs")))?
        };
        let db = self.db.lock().unwrap();
        // First, so that a crash in between leaves folders that the next start takes again.
        for version in gone.iter().map(|r| &r.manifest.version).chain(&lost) {
            db.forget_release(LOCAL, id, version).map_err(internal)?;
        }
        for release in gone {
            fs::remove_dir_all(&release.folder).map_err(|e| crate::at(&release.folder, e))?;
        }
        let data = self.home.addon_data(id);
        match fs::remove_dir_all(&data) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(crate::at(&data, e)),
            _ => Ok(()),
        }
    }
}

fn prune(catalog: &mut Catalog, db: &Db, id: &str) {
    for release in catalog.prune(id) {
        let version = &release.manifest.version;
        // First, so that a crash in between leaves a folder that the next start takes again.
        if let Err(e) = db.forget_release(LOCAL, id, version) {
            eprintln!("release {version} of {id} stays: {e}");
            continue;
        }
        if let Err(e) = fs::remove_dir_all(&release.folder) {
            eprintln!("{}: {e}", release.folder.display());
        }
    }
}
