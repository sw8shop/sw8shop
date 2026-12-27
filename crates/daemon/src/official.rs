//! Official addons: the newest release of sw8shop names them, and each one has a list at the source of
//! updates that the release key of sw8shop signs, with the releases of that addon. Only that signature
//! makes a release official, never a name, a folder or a manifest.

use crate::{
    Daemon, Result,
    create::Scratch,
    internal,
    package::{self, MOST_BYTES, Staged},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Stdio,
};
use sw8_protocol::{
    Home,
    client::{AddonPackage, Error, ErrorCode, OfficialAddon},
};

const SOURCE: &str = "https://sw8shop.com/updates/stable";
/// The key that signs the releases of sw8shop.
const RELEASE_KEY: &str = include_str!("../../../packaging/allowed_signers");
const SUMS: &str = "SHA256SUMS";
const SIGNATURE: &str = "SHA256SUMS.sig";
const LIST: &str = "addons.json";
/// Of the newest release of sw8shop, at the top of the source. It names the official addons.
const RELEASE: &str = "release.json";

/// A release in the list. Each target has its own: `sw8_platform::TARGET`.
#[derive(Serialize, Deserialize, Clone)]
pub struct Listed {
    pub id: String,
    pub version: String,
    pub target: String,
    pub digest: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub plans: bool,
}

/// The list of one addon, with a valid signature.
struct Signed {
    id: String,
    sums: String,
    addons: Vec<Listed>,
}

/// The SHA-256 that `sums`, a `SHA256SUMS`, names for this file.
pub(crate) fn sum<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    let mut named = sums.lines().filter_map(|line| line.split_once("  "));
    named.find(|(_, file)| *file == name).map(|(sum, _)| sum)
}

/// `addons.json`.
#[derive(Deserialize)]
struct List {
    addons: Vec<Listed>,
}

impl Signed {
    fn official(&self) -> HashSet<(String, String)> {
        self.addons.iter().map(|a| (a.id.clone(), a.digest.clone())).collect()
    }

    /// The highest stable version.
    fn newest(&self) -> Option<&Listed> {
        let stable = |a: &&Listed| Version::parse(&a.version).ok().filter(|v| v.pre.is_empty());
        self.addons.iter().filter_map(|a| Some((stable(&a)?, a))).max_by(|x, y| x.0.cmp(&y.0)).map(|(_, a)| a)
    }
}

/// The entry of the package in `folder` for the list, as a release for this target.
pub fn entry(folder: &Path) -> Result<Listed> {
    let manifest = package::read(folder)?;
    let digest = package::digest(folder).map_err(internal)?;
    let plans = manifest.agent.as_ref().is_some_and(|agent| agent.plan);
    let package::Manifest { id, version, name, description, .. } = manifest;
    Ok(Listed { id, version, target: sw8_platform::TARGET.into(), digest, name, description, plans })
}

/// `<home>/update/url` replaces the public source, as for `sw8shop update`.
pub(crate) fn source(home: &Home) -> String {
    let url = fs::read_to_string(home.0.join("update/url")).map(|url| url.trim().to_owned());
    url.as_deref().unwrap_or(SOURCE).trim_end_matches('/').to_owned()
}

/// Where the list of `id` and its releases are.
fn addon_source(home: &Home, id: &str) -> String {
    format!("{}/addons/{id}", source(home))
}

/// Writes into `folder` the keys whose signature counts: those of `<home>/update/allowed_signers`, as for
/// `sw8shop update`, else the release key.
pub(crate) fn keys(home: &Home, folder: &Path) -> io::Result<PathBuf> {
    let keys = match fs::read_to_string(home.0.join("update/allowed_signers")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => RELEASE_KEY.to_owned(),
        keys => keys?,
    };
    let file = folder.join("allowed_signers");
    fs::write(&file, keys)?;
    Ok(file)
}

pub(crate) fn sha256(file: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// `SHA256SUMS` in `folder` with a valid signature, and the content of `name` that it names.
pub(crate) fn signed(
    folder: &Path,
    keys: &Path,
    name: &str,
) -> std::result::Result<(String, Vec<u8>), String> {
    let read = |name| fs::read(folder.join(name)).map_err(|e| format!("{name}: {e}"));
    // Each one is read once: what was checked is what counts.
    let sums = read(SUMS)?;
    let mut verify = sw8_platform::system("ssh-keygen")
        .args(["-Y", "verify", "-I", "sw8shop", "-n", "sw8shop-release", "-f"])
        .arg(keys)
        .arg("-s")
        .arg(folder.join(SIGNATURE))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ssh-keygen: {e}"))?;
    let written = verify.stdin.take().map(|mut stdin| io::Write::write_all(&mut stdin, &sums));
    let verified = verify.wait().map_err(|e| format!("ssh-keygen: {e}"))?.success();
    // Right after a release, a cache of the site can serve the two files of different releases.
    let mixed = "Right after a release this can last some minutes, so try again later.";
    if !verified || !matches!(written, Some(Ok(()))) {
        return Err(format!("{SUMS} has no valid signature of the sw8shop release key. {mixed}"));
    }
    let content = read(name)?;
    let sums = String::from_utf8_lossy(&sums).into_owned();
    if sum(&sums, name) != Some(&format!("{:x}", Sha256::digest(&content))) {
        return Err(format!("{name} is not the one that {SUMS} names. {mixed}"));
    }
    Ok((sums, content))
}

/// `SHA256SUMS`, its signature and `addons.json` of `id` in `folder`.
fn verify(folder: &Path, keys: &Path, id: &str) -> std::result::Result<Signed, String> {
    let (sums, list) = signed(folder, keys, LIST)?;
    let list: List = serde_json::from_slice(&list).map_err(|e| format!("{LIST}: {e}"))?;
    // The same key signs every list, so one could name a release of another addon.
    if let Some(other) = list.addons.iter().find(|a| a.id != id) {
        return Err(format!("the list of {id} names {} {}", other.id, other.version));
    }
    let addons = list.addons.into_iter().filter(|a| a.target == sw8_platform::TARGET).collect();
    Ok(Signed { id: id.to_owned(), sums, addons })
}

/// What the lists that this computer keeps name. Each one is checked again with the keys of now.
pub fn kept(home: &Home) -> HashSet<(String, String)> {
    let mut all = HashSet::new();
    let checked = Scratch::new(package::unfinished(home)).and_then(|scratch| {
        let keys = keys(home, &scratch.0).map_err(internal)?;
        for addon in fs::read_dir(home.official()).into_iter().flatten().flatten() {
            let id = addon.file_name().to_string_lossy().into_owned();
            for list in fs::read_dir(addon.path()).into_iter().flatten().flatten() {
                match verify(&list.path(), &keys, &id) {
                    Ok(signed) => all.extend(signed.official()),
                    Err(e) => eprintln!("{} names no official addons: {e}", list.path().display()),
                }
            }
        }
        Ok(())
    });
    if let Err(e) = checked {
        eprintln!("the official addons are not known: {e}");
    }
    all
}

/// Each URL into its file, all at once. Files arrive before `SHA256SUMS` checks them, so none may be
/// larger than a package. They end within the 120 s that a client waits for a change, with an error that
/// says why.
pub(crate) async fn fetch(files: &[(String, PathBuf)]) -> Result<()> {
    let mut curl = tokio::process::Command::from(sw8_platform::system("curl"));
    curl.args(["-fsSL", "--parallel", "--fail-early", "--proto", "=https,file", "--max-time", "100"]);
    curl.arg("--max-filesize").arg(MOST_BYTES.to_string());
    for (url, to) in files {
        curl.arg("-o").arg(to).arg(url);
    }
    let out = curl.stdin(Stdio::null()).kill_on_drop(true).output().await.map_err(internal)?;
    if !out.status.success() {
        let urls: Vec<&str> = files.iter().map(|(url, _)| url.as_str()).collect();
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let message = format!("cannot download {}: {why}", urls.join(", "));
        return Err(Error::new(ErrorCode::NotReady, message));
    }
    Ok(())
}

fn not_listed(message: String) -> Error {
    Error::new(ErrorCode::NotFound, message)
}

/// The newest release of sw8shop, from its signed `release.json`.
#[derive(Deserialize)]
pub(crate) struct Release {
    pub version: String,
    /// Its `OLDEST_PROTOCOL`.
    pub protocol: Option<u32>,
    /// Its official addons.
    pub addons: Vec<String>,
    /// The `SHA256SUMS` that names its files.
    #[serde(skip)]
    pub sums: String,
}

impl Daemon {
    /// Downloads it into `<folder>/release`.
    pub(crate) async fn release(&self, folder: &Path) -> Result<Release> {
        let at = folder.join("release");
        fs::create_dir(&at).map_err(internal)?;
        let source = source(&self.home);
        fetch(&[SUMS, SIGNATURE, RELEASE].map(|name| (format!("{source}/{name}"), at.join(name)))).await?;
        let home = self.home.clone();
        let checked = tokio::task::spawn_blocking(move || {
            let keys = keys(&home, &at).map_err(internal)?;
            signed(&at, &keys, RELEASE).map_err(|e| Error::new(ErrorCode::NotReady, e))
        });
        let (sums, release) = checked.await.map_err(internal)??;
        let release: Release =
            serde_json::from_slice(&release).map_err(|e| internal(format!("{RELEASE}: {e}")))?;
        // Each one becomes a folder name.
        for id in &release.addons {
            package::check_id("addon", id)?;
        }
        Ok(Release { sums, ..release })
    }

    async fn official(&self, folder: &Path) -> Result<Vec<String>> {
        Ok(self.release(folder).await?.addons)
    }

    /// Downloads the list of each of `ids` into `<folder>/<id>`, checks it and keeps it for the next start.
    async fn signed_lists(&self, folder: &Path, ids: &[String]) -> Result<Vec<Signed>> {
        let mut files = vec![];
        for id in ids {
            fs::create_dir(folder.join(id)).map_err(internal)?;
            let source = addon_source(&self.home, id);
            files.extend(
                [SUMS, SIGNATURE, LIST].map(|name| (format!("{source}/{name}"), folder.join(id).join(name))),
            );
        }
        fetch(&files).await?;
        let (home, at) = (self.home.clone(), folder.to_owned());
        let ids = ids.to_vec();
        let signed = tokio::task::spawn_blocking(move || {
            let keys = keys(&home, &at).map_err(internal)?;
            let mut all = vec![];
            for id in ids {
                let signed =
                    verify(&at.join(&id), &keys, &id).map_err(|e| Error::new(ErrorCode::NotReady, e))?;
                keep(&home, &at.join(&id), &signed).map_err(internal)?;
                all.push(signed);
            }
            Ok::<_, Error>(all)
        });
        let signed = signed.await.map_err(internal)??;
        let mut catalog = self.catalog.lock().unwrap();
        for list in &signed {
            catalog.official.extend(list.official());
        }
        Ok(signed)
    }

    /// The newest stable version of each official addon.
    pub async fn official_addons(&self) -> Result<Vec<OfficialAddon>> {
        let scratch = Scratch::new(package::unfinished(&self.home))?;
        let ids = self.official(&scratch.0).await?;
        let lists = self.signed_lists(&scratch.0, &ids).await?;
        let newest = lists.iter().filter_map(Signed::newest).map(|a| OfficialAddon {
            id: a.id.clone(),
            name: a.name.clone(),
            description: a.description.clone(),
            version: a.version.clone(),
            plans: a.plans,
        });
        Ok(newest.collect())
    }

    /// The newest one.
    pub async fn download_addon(&self, addon: &str) -> Result<AddonPackage> {
        let scratch = Scratch::new(package::unfinished(&self.home))?;
        if !self.official(&scratch.0).await?.iter().any(|id| id == addon) {
            return Err(not_listed(format!("{addon:?} is not an official addon")));
        }
        let lists = self.signed_lists(&scratch.0, &[addon.to_owned()]).await?;
        let signed = &lists[0];
        let none = || not_listed(format!("{addon:?} is not an official addon with a stable release"));
        let listed = signed.newest().ok_or_else(none)?;
        // Downloaded first, so that a failure leaves the own build there.
        let package = self.install_listed(&scratch.0, signed, listed, true).await?;
        Ok(package)
    }

    /// For each installed official addon: its newest version there, when it is newer than every
    /// installed one. One that fails does not stop the others. Machine store also comes to a computer
    /// where a project names it and it is missing: such a project had SSH store, see `RENAMED`.
    pub async fn update_addons(&self) -> Result<Vec<AddonPackage>> {
        let scratch = Scratch::new(package::unfinished(&self.home))?;
        let mut ids = self.official(&scratch.0).await?;
        let renamed = Some(crate::portable::RENAMED.1).filter(|id| self.uses(id).unwrap_or(false));
        ids.retain(|id| self.catalog.lock().unwrap().releases(id).is_some() || renamed == Some(id.as_str()));
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let lists = self.signed_lists(&scratch.0, &ids).await?;
        let due: Vec<(&Signed, &Listed)> = {
            let catalog = self.catalog.lock().unwrap();
            let newer = |listed: &Listed| {
                let version = Version::parse(&listed.version).ok();
                let all = catalog.releases(&listed.id).unwrap_or_default();
                all.iter().all(|r| Version::parse(&r.manifest.version).ok() < version)
            };
            lists.iter().filter_map(|list| Some((list, list.newest()?))).filter(|(_, l)| newer(l)).collect()
        };
        let (mut installed, mut failed) = (vec![], vec![]);
        for (signed, listed) in due {
            match self.install_listed(&scratch.0, signed, listed, false).await {
                Ok(package) => installed.push(package),
                Err(e) => failed.push(format!("{} {}: {}", listed.id, listed.version, e.message)),
            }
        }
        match failed.is_empty() {
            true => Ok(installed),
            false => Err(Error::new(ErrorCode::ActionFailed, failed.join("\n"))),
        }
    }

    /// `over_own`: it takes the place of the releases that are not official. What the addon keeps stays.
    async fn install_listed(
        &self,
        folder: &Path,
        signed: &Signed,
        listed: &Listed,
        over_own: bool,
    ) -> Result<AddonPackage> {
        let Listed { id, version, digest, .. } = listed.clone();
        if let Some(release) = self.intact(&id, &version).await?
            && release.digest == digest
        {
            if over_own {
                self.drop_own(&id)?;
            }
            return Ok(self.catalog.lock().unwrap().describe(&release));
        }
        let archive = format!("sw8shop-addon-{id}-{version}-{}.tar.gz", sw8_platform::TARGET);
        let folder = folder.join(&signed.id);
        fetch(&[(format!("{}/{archive}", addon_source(&self.home, &id)), folder.join(&archive))]).await?;
        let named = sum(&signed.sums, &archive).map(str::to_owned);
        let home = self.home.clone();
        let staged = tokio::task::spawn_blocking(move || {
            let file = folder.join(&archive);
            if sha256(&file).map_err(internal)?.as_str() != named.as_deref().unwrap_or_default() {
                let message = format!("{archive} is not the one that {SUMS} names. Try again later.");
                return Err(Error::new(ErrorCode::NotReady, message));
            }
            let unpacked = folder.join(format!("{id}-{version}"));
            fs::create_dir(&unpacked).map_err(internal)?;
            let tar = sw8_platform::system("tar")
                .arg("-xzf")
                .arg(&file)
                .arg("-C")
                .arg(&unpacked)
                .output()
                .map_err(internal)?;
            if !tar.status.success() {
                return Err(internal(format!("{archive}: {}", String::from_utf8_lossy(&tar.stderr).trim())));
            }
            let staged = Staged::copy(&home, &unpacked.join(format!("sw8shop-addon-{id}")), Some(&id))?;
            if staged.digest != digest {
                return Err(internal(format!("{archive} does not have the content that the list names")));
            }
            Ok(staged)
        });
        let staged = staged.await.map_err(internal)??;
        if over_own {
            self.drop_own(&listed.id)?;
        }
        self.install(staged).await
    }
}

/// Into `<home>/official/<id>/<SHA-256 of SHA256SUMS>`. A list names only what the site has now, so an
/// earlier one stays while it alone names an installed release.
fn keep(home: &Home, folder: &Path, signed: &Signed) -> io::Result<()> {
    // Its cleanup would remove the folder that another download of the list still fills.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    let lists = home.official().join(&signed.id);
    fs::create_dir_all(&lists)?;
    let name = format!("{:x}", Sha256::digest(&signed.sums));
    let new = lists.join(format!(".new-{name}-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&new)?;
    for file in [SUMS, SIGNATURE, LIST] {
        fs::copy(folder.join(file), new.join(file))?;
    }
    if fs::rename(&new, lists.join(&name)).is_err() {
        // Kept already.
        fs::remove_dir_all(&new)?;
    }
    let official = signed.official();
    let needed = |list: &Path| {
        let list = fs::read(list.join(LIST)).ok().and_then(|text| serde_json::from_slice::<List>(&text).ok());
        list.is_some_and(|list| {
            let mut only =
                list.addons.into_iter().filter(|a| !official.contains(&(a.id.clone(), a.digest.clone())));
            only.any(|a| home.packages().join(a.digest).exists())
        })
    };
    for list in fs::read_dir(&lists)?.flatten() {
        if list.file_name() != *name && !needed(&list.path()) {
            let _ = fs::remove_dir_all(list.path());
        }
    }
    Ok(())
}
