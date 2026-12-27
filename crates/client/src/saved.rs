//! The remote sw8shops that the user connected. A device that has no daemon, as a phone, keeps the index
//! itself, in the file and the format of a daemon, see `Home::machines`.

use anyhow::Context;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Write},
    net::IpAddr,
    path::Path,
};
use sw8_peer::SshTarget;
use sw8_platform::Private;
use sw8_protocol::client::{MOST_HOSTS, Machine, MachineKind, is_host};
use uuid::Uuid;

/// A `Machine` whose `ssh` is a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub target: SshTarget,
    pub name: Option<String>,
    pub called: Option<String>,
    pub hosts: Vec<String>,
}

impl Entry {
    pub fn new(target: SshTarget) -> Entry {
        Entry { target, name: None, called: None, hosts: vec![] }
    }

    pub fn of(machine: Machine) -> Result<Entry, String> {
        let Machine { ssh, name, called, hosts, .. } = machine;
        Ok(Entry { target: SshTarget::new(&ssh)?, name, called, hosts })
    }

    /// With what the computer answered to `Reach`, cut to what the index takes.
    pub fn told(&self, name: &str, hosts: Vec<String>) -> Entry {
        let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
        Entry {
            called: Some(name.trim().to_owned()).filter(|name| !name.is_empty()),
            hosts: hosts.into_iter().filter(|host| is_host(host)).take(MOST_HOSTS).collect(),
            ..self.clone()
        }
    }

    /// `found`: one more address, that another computer knows.
    pub fn range(&self, found: Option<&str>) -> Range {
        let hosts = self.hosts.iter().map(String::as_str).chain([self.target.host()]).chain(found);
        hosts.map(range).max().unwrap_or(Range::Home)
    }
}

/// From where the addresses of a computer lead to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    /// Only from its own network.
    Home,
    Wide,
    /// Also over Tailscale.
    Tailscale,
}

fn range(host: &str) -> Range {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    let (tailscale, home) = match name.split('%').next().unwrap_or_default().parse() {
        Ok(IpAddr::V4(ip)) => (
            ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
            ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        ),
        Ok(IpAddr::V6(ip)) => (
            ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
            ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
        ),
        Err(_) => (name.ends_with(".ts.net"), name.ends_with(".local") || !name.contains('.')),
    };
    match (tailscale, home) {
        (true, _) => Range::Tailscale,
        (_, true) => Range::Home,
        _ => Range::Wide,
    }
}

/// A damaged file is an error and stays as it is.
pub fn read(file: &Path) -> anyhow::Result<BTreeMap<Uuid, Entry>> {
    let machines: Vec<Machine> = match fs::read(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        text => serde_json::from_slice(&text.with_context(|| file.display().to_string())?)
            .with_context(|| file.display().to_string())?,
    };
    let entries = machines.into_iter().map(|m| {
        let id = m.id;
        let entry = Entry::of(m).map_err(anyhow::Error::msg);
        Ok((id, entry.with_context(|| file.display().to_string())?))
    });
    entries.collect()
}

/// After an error the old file is still there.
pub fn write(file: &Path, entries: &BTreeMap<Uuid, Entry>) -> anyhow::Result<()> {
    let machines: Vec<_> = entries
        .iter()
        .map(|(id, e)| Machine {
            id: *id,
            ssh: e.target.as_str().into(),
            name: e.name.clone(),
            called: e.called.clone(),
            hosts: e.hosts.clone(),
            kind: MachineKind::RemoteSw8shop,
        })
        .collect();
    // Private, and an existing one stays, as a daemon makes it.
    let home = file.parent().context("no folder")?;
    DirBuilder::new().recursive(true).private().create(home).context("the folder of sw8shop")?;
    let new = file.with_extension(format!("{}.new", std::process::id()));
    let written = (|| {
        let mut out = OpenOptions::new().write(true).create(true).truncate(true).private().open(&new)?;
        out.write_all(&serde_json::to_vec_pretty(&machines)?)?;
        out.sync_all()?;
        fs::rename(&new, file)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written.with_context(|| format!("cannot save {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_the_user_connected() {
        let dir = std::env::temp_dir().join(format!("sw8-saved-{}", std::process::id()));
        let file = dir.join("h/machines.json");
        let entry = Entry::new(SshTarget::new("me@studio").unwrap());
        let entry = entry.told(" Stu\ndio ", vec!["studio.local".into(), "-oProxyCommand=x".into()]);
        assert_eq!(
            (entry.called.as_deref(), &entry.hosts[..]),
            (Some("Studio"), &["studio.local".into()][..])
        );
        let one = BTreeMap::from([(Uuid::from_u128(1), entry)]);
        assert!(read(&file).unwrap().is_empty());
        assert!(!dir.exists(), "reading creates nothing");
        write(&file, &one).unwrap();
        assert_eq!(read(&file).unwrap(), one);
        write(&file, &BTreeMap::new()).unwrap();
        assert!(read(&file).unwrap().is_empty());
        let bad = r#"[{"id":"00000000-0000-0000-0000-000000000001","ssh":"-oProxyCommand=x","kind":"remote_sw8shop"}]"#;
        for damaged in ["{", bad] {
            fs::write(&file, damaged).unwrap();
            assert!(read(&file).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn knows_from_where_an_address_leads() {
        for home in
            ["studio", "Studio.local.", "192.168.1.4", "172.20.0.1", "169.254.1.1", "fe80::1%en0", "fd00::1"]
        {
            assert_eq!(range(home), Range::Home, "{home}");
        }
        for wide in ["studio.example.com", "100.128.0.1", "172.32.0.1", "2001:db8::1"] {
            assert_eq!(range(wide), Range::Wide, "{wide}");
        }
        for tailscale in ["studio.tail1.ts.net", "100.64.0.1", "100.127.0.1", "fd7a:115c:a1e0::1"] {
            assert_eq!(range(tailscale), Range::Tailscale, "{tailscale}");
        }
    }
}
