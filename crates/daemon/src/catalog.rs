//! Which addons this installation has and what each one can do. It knows none by name and can get
//! more while the daemon runs. Where they come from is not decided here.

use crate::package::{Release, lost as lost_release};
use semver::Version;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};
use sw8_protocol::client::{AddonPackage, AddonRelease, Publisher};

/// Empty is fine: then there are only projects and plain terminals.
#[derive(Debug, Default)]
pub struct Catalog {
    /// Newest first and never empty.
    packages: BTreeMap<String, Vec<Arc<Release>>>,
    /// Versions that were installed once and cannot be used until somebody repairs them.
    lost: BTreeMap<String, BTreeSet<String>>,
    /// Ids and digests of the releases that signed releases of sw8shop name.
    pub(crate) official: HashSet<(String, String)>,
}

impl Catalog {
    /// Adds a release to its addon.
    pub(crate) fn register_release(&mut self, release: Release) {
        let id = &release.manifest.id;
        let all = self.packages.entry(id.clone()).or_default();
        // The same content in another folder, or a repair.
        all.retain(|r| r.manifest.version != release.manifest.version);
        if let Some(lost) = self.lost.get_mut(id) {
            lost.remove(&release.manifest.version);
        }
        all.push(Arc::new(release));
        all.sort_by_cached_key(|r| Reverse(Version::parse(&r.manifest.version).ok()));
    }

    /// Remembers those of `known` that are not here.
    pub(crate) fn lose(&mut self, known: Vec<(String, String)>) {
        for (id, version) in known {
            if !self.releases(&id).unwrap_or_default().iter().any(|r| r.manifest.version == version) {
                self.lost.entry(id).or_default().insert(version);
            }
        }
    }

    /// Newest first. `None`: there is none.
    pub(crate) fn releases(&self, name: &str) -> Option<&[Arc<Release>]> {
        self.packages.get(name).map(Vec::as_slice)
    }

    /// The newest version that was ever here, if somebody must repair it: an older one does not take its place.
    fn gone(&self, name: &str) -> Option<&str> {
        let newest = self.lost.get(name)?.iter().max_by_key(|v| Version::parse(v).ok())?;
        self.newer(name, newest).is_none().then_some(newest.as_str())
    }

    /// One that is installed or damaged and newer than `version`.
    pub(crate) fn newer(&self, name: &str, version: &str) -> Option<&str> {
        let here = self.releases(name).unwrap_or_default().iter().map(|r| &r.manifest.version);
        let known = here.chain(self.lost.get(name).into_iter().flatten());
        known.map(String::as_str).find(|v| Version::parse(v).ok() > Version::parse(version).ok())
    }

    pub(crate) fn version(&self, name: &str, version: &str) -> Option<Arc<Release>> {
        self.releases(name)?.iter().find(|r| r.manifest.version == version).cloned()
    }

    /// The newest one, which every project uses.
    pub(crate) fn release(&self, name: &str) -> Result<Arc<Release>, String> {
        self.find(name)?;
        match (self.gone(name), self.releases(name).and_then(<[_]>::first)) {
            (None, Some(newest)) => Ok(newest.clone()),
            (gone, _) => Err(lost_release(name, gone.unwrap_or_default())),
        }
    }

    /// Only an install can bring what a project wants. A damaged release is not missing.
    pub(crate) fn is_missing(&self, name: &str) -> bool {
        !self.packages.contains_key(name) && !self.lost.contains_key(name)
    }

    pub(crate) fn ids(&self) -> Vec<String> {
        self.packages.keys().cloned().collect()
    }

    pub(crate) fn publisher(&self, release: &Release) -> Publisher {
        match self.official.contains(&(release.manifest.id.clone(), release.digest.clone())) {
            true => Publisher::Official,
            false => Publisher::ThirdParty,
        }
    }

    pub(crate) fn describe(&self, release: &Release) -> AddonPackage {
        let all = self.releases(&release.manifest.id).unwrap_or_default();
        let one = |r: &Arc<Release>| AddonRelease {
            version: r.manifest.version.clone(),
            release: r.digest.clone(),
            publisher: self.publisher(r),
        };
        let releases = all.iter().map(one).collect();
        let publisher = self.publisher(release);
        let offered =
            include_str!("../../../packaging/addons").lines().any(|line| line == release.manifest.id);
        let withdrawn = publisher == Publisher::Official && !offered;
        AddonPackage { releases, publisher, withdrawn, ..release.info() }
    }

    /// Takes out the releases of `id` that are not its newest and that nothing else holds.
    pub(crate) fn prune(&mut self, id: &str) -> Vec<Arc<Release>> {
        let Some(all) = self.packages.get_mut(id) else { return vec![] };
        let newest = all[0].digest.clone();
        let stays = |r: &Arc<Release>| r.digest == newest || Arc::strong_count(r) > 1;
        let (stay, gone) = std::mem::take(all).into_iter().partition(stays);
        *all = stay;
        gone
    }

    /// Takes out every release of `id`, and what is known of its lost ones. `None`, and nothing changes,
    /// while something else holds one, such as a running agent.
    pub(crate) fn uninstall(&mut self, id: &str) -> Option<(Vec<Arc<Release>>, BTreeSet<String>)> {
        if self.releases(id)?.iter().any(|r| Arc::strong_count(r) > 1) {
            return None;
        }
        Some((self.packages.remove(id)?, self.lost.remove(id).unwrap_or_default()))
    }

    /// Takes out the releases of `id` that are not official, and what is known of its lost ones, for the
    /// official one that comes in their place. `None`, and nothing changes, while something holds one.
    pub(crate) fn take_own(&mut self, id: &str) -> Option<(Vec<Arc<Release>>, BTreeSet<String>)> {
        let all = self.packages.remove(id).unwrap_or_default();
        let (stay, own): (Vec<_>, Vec<_>) =
            all.iter().cloned().partition(|r| self.publisher(r) == Publisher::Official);
        drop(all);
        if own.iter().any(|r| Arc::strong_count(r) > 1) {
            let mut all: Vec<_> = stay.into_iter().chain(own).collect();
            all.sort_by_key(|r| std::cmp::Reverse(Version::parse(&r.manifest.version).ok()));
            self.packages.insert(id.into(), all);
            return None;
        }
        if !stay.is_empty() {
            self.packages.insert(id.into(), stay);
        }
        Some((own, self.lost.remove(id).unwrap_or_default()))
    }

    /// With the newest release of each.
    pub(crate) fn packages(&self) -> Vec<AddonPackage> {
        self.packages.values().filter_map(|all| all.first()).map(|r| self.describe(r)).collect()
    }

    /// An error says what there is instead.
    pub fn find(&self, name: &str) -> Result<(), String> {
        if self.packages.contains_key(name) {
            return Ok(());
        }
        if self.lost.contains_key(name) {
            return Err(lost_release(name, self.gone(name).unwrap_or_default()));
        }
        Err(match self.packages.is_empty() {
            true => format!("no addon {name:?}, this installation has none"),
            false => {
                let names: Vec<_> = self.packages.keys().map(String::as_str).collect();
                format!("no addon {name:?}, there is: {}", names.join(", "))
            }
        })
    }
}
