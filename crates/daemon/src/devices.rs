//! The user's other computers on the Tailscale network of this computer, see `Devices`. This only reads the
//! status of Tailscale.

use crate::{Daemon, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use sw8_peer::SshTarget;
use sw8_protocol::client::{Device, MOST_HOSTS, Machine, MachineKind, Peer, Reply, is_host};
use tokio::time::timeout;

/// For one program or one lookup. The user waits at the form.
const LONGEST: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    this: Node,
    #[serde(default)]
    peer: Option<BTreeMap<String, Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(rename = "UserID")]
    user: u64,
    #[serde(rename = "TailscaleIPs", default)]
    ips: Option<Vec<String>>,
    #[serde(default)]
    online: bool,
}

impl Node {
    fn dns(&self) -> &str {
        self.dns_name.trim_end_matches('.')
    }

    fn label(&self) -> &str {
        self.dns().split('.').next().unwrap_or_default()
    }

    fn has_name(&self, name: &str) -> bool {
        same_name(name, &self.host_name) || same_name(name, self.label())
    }

    /// `host`: where `ssh` connects.
    fn is_at(&self, host: &str) -> bool {
        let is = |own: &str| own.eq_ignore_ascii_case(host.trim_end_matches('.'));
        is(self.dns()) || is(self.label()) || self.ips.iter().flatten().any(|ip| is(ip))
    }
}

/// A machine of the index, and where `ssh` connects for it.
struct Known {
    machine: Machine,
    host: String,
}

impl Daemon {
    /// See `Devices`.
    pub async fn devices(&self) -> Result<Vec<Device>> {
        let Some(status) = status().await else { return Ok(vec![]) };
        let mut known = vec![];
        for machine in self.machines()?.into_iter().filter(|m| m.kind == MachineKind::RemoteSw8shop) {
            known.push(Known { host: host_of(&machine.ssh).await, machine });
        }
        // Tailscale can leave the names out of the DNS of a computer.
        let own = timeout(LONGEST, tokio::net::lookup_host((status.this.dns(), 22))).await;
        let named = own.is_ok_and(|found| found.is_ok());
        let peers = self.peers.lock().unwrap().clone();
        Ok(choose(&status, &known, &peers, named))
    }

    /// See `Reach`.
    pub async fn reach(&self) -> Reply {
        let mut hosts = sw8_platform::names();
        if let Some(Status { this, .. }) = status().await {
            hosts.push(this.dns().to_owned());
            hosts.extend(this.ips.into_iter().flatten().find(|ip| !ip.contains(':')));
        }
        hosts.retain(|host| is_host(host));
        hosts.truncate(MOST_HOSTS);
        Reply::Reach { name: sw8_platform::computer_name(), hosts }
    }
}

/// `None`: Tailscale is not there or is off.
async fn status() -> Option<Status> {
    let mut command = Command::new(program()?);
    // Without it the program of the Mac app can take itself for the app.
    command.args(["status", "--json"]).env("TAILSCALE_BE_CLI", "1");
    let status: Status = serde_json::from_slice(&output(command).await?).ok()?;
    (status.backend_state == "Running").then_some(status)
}

fn program() -> Option<PathBuf> {
    let usual: Vec<PathBuf> = if cfg!(windows) {
        std::env::var_os("ProgramFiles")
            .map(|programs| Path::new(&programs).join("Tailscale").join("tailscale.exe"))
            .into_iter()
            .collect()
    } else {
        // The PATH of a daemon that the window started has none of them.
        let all = [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ];
        all.map(PathBuf::from).into()
    };
    usual.into_iter().find(|program| program.is_file())
}

async fn output(mut command: Command) -> Option<Vec<u8>> {
    sw8_platform::no_window(&mut command);
    command.stdin(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    let output = timeout(LONGEST, command.kill_on_drop(true).output()).await.ok()?.ok()?;
    output.status.success().then_some(output.stdout)
}

/// `target` can be an alias of the user's ssh settings.
async fn host_of(target: &str) -> String {
    let mut command = Command::new("ssh");
    command.args(["-G", "--", target]);
    let settings = output(command).await.unwrap_or_default();
    let settings = String::from_utf8_lossy(&settings);
    let host = settings.lines().find_map(|line| line.strip_prefix("hostname "));
    host.unwrap_or(target).trim().to_owned()
}

/// `named`: the names of Tailscale work on this computer.
fn choose(status: &Status, known: &[Known], peers: &[Peer], named: bool) -> Vec<Device> {
    let others = status.peer.iter().flat_map(BTreeMap::values);
    // sw8shop runs on no other system. The network of a company also has the computers of others.
    let nodes: Vec<&Node> = others
        .filter(|node| ["macOS", "windows"].contains(&node.os.as_str()) && node.user == status.this.user)
        .collect();
    // A name that two devices have says nothing.
    let called = |node: &Node, name: &str| {
        node.has_name(name) && nodes.iter().filter(|other| other.has_name(name)).count() == 1
    };
    let mut devices: Vec<Device> = nodes
        .iter()
        .filter_map(|node| {
            let peer = peers.iter().find(|peer| called(node, &peer.name)).map(|peer| peer.id);
            let machine = known.iter().find(|Known { machine, host }| {
                Some(machine.id) == peer
                    || node.is_at(host)
                    || called(node, host.strip_suffix(".local").unwrap_or(host))
                    || machine.hosts.iter().any(|host| node.is_at(host))
                    || machine.name.iter().chain(&machine.called).any(|name| called(node, name))
            });
            let id = machine.map(|known| known.machine.id);
            let ip = node.ips.iter().flatten().next().map(String::as_str);
            let address = if named && !node.dns().is_empty() { node.dns() } else { ip? };
            // It goes into an ssh command, after `user@`.
            let fits = SshTarget::new(address).is_ok() && !address.contains(['@', '/']);
            let shown: String = node.host_name.chars().filter(|c| !c.is_control()).collect();
            let name = if shown.trim().is_empty() { node.label().to_owned() } else { shown };
            let os = node.os.to_lowercase();
            fits.then(|| Device {
                name,
                address: address.into(),
                os,
                online: node.online,
                known: id.is_some(),
                id,
                peer,
            })
        })
        .collect();
    devices.sort_by_key(|device| (device.name.to_lowercase(), device.address.clone()));
    devices
}

/// `plain` is a host name that a system made from a name such as `shown`: "Zoes-Mac-mini" from
/// "Zoë’s Mac mini". Each system replaces the letters outside ASCII in its own way, so each of them can
/// stand for one letter or for none.
pub fn same_name(plain: &str, shown: &str) -> bool {
    let letters = |c: &char| c.is_alphanumeric() || !c.is_ascii();
    let plain: Vec<char> = plain.to_lowercase().chars().filter(letters).collect();
    let shown: Vec<char> = shown.to_lowercase().chars().filter(letters).collect();
    // With mostly such letters it would match anything.
    if shown.iter().filter(|c| c.is_ascii()).count() * 2 <= shown.len() {
        return !plain.is_empty() && plain == shown;
    }
    // How much of `plain` the letters so far can have used.
    let mut used = vec![0];
    for c in shown {
        let mut next: Vec<usize> = used
            .iter()
            .filter(|at| plain.get(**at).is_some_and(|p| *p == c || !c.is_ascii()))
            .map(|at| at + 1)
            .collect();
        if !c.is_ascii() {
            next.extend(&used);
        }
        next.sort_unstable();
        next.dedup();
        used = next;
    }
    used.contains(&plain.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn only_computers_of_the_user_are_listed() {
        let node = |host: &str, label: &str, os: &str, user: u64, ip: &str, online: bool| {
            serde_json::json!({ "HostName": host, "DNSName": format!("{label}.tail1.ts.net."), "OS": os,
                "UserID": user, "TailscaleIPs": [ip], "Online": online })
        };
        let status: Status = serde_json::from_value(serde_json::json!({
            "BackendState": "Running",
            "Self": node("Studio", "studio", "macOS", 1, "100.64.0.1", true),
            "Peer": {
                "a": node("Zoë’s Mac mini", "zos-mac-mini", "macOS", 1, "100.64.0.2", true),
                "b": node("DESKTOP-1", "desktop-1", "windows", 1, "100.64.0.3", false),
                "c": node("localhost", "iphone", "iOS", 1, "100.64.0.4", true),
                "d": node("Colleague", "colleague", "macOS", 2, "100.64.0.5", true),
                "e": node("Paired", "paired", "macOS", 1, "100.64.0.6", true),
                "f": node("Alias", "alias", "macOS", 1, "100.64.0.7", true),
                "g": node("Bad", "-oProxyCommand", "macOS", 1, "100.64.0.8", true),
            },
        }))
        .unwrap();
        let known = |name: Option<&str>, host: &str| Known {
            machine: Machine {
                id: Uuid::new_v4(),
                ssh: "x".into(),
                name: name.map(Into::into),
                called: None,
                hosts: vec![],
                kind: MachineKind::RemoteSw8shop,
            },
            host: host.into(),
        };
        let known = [known(Some("Paired"), "192.168.1.9"), known(None, "100.64.0.7")];
        let peer = Peer { id: Uuid::new_v4(), name: "Zoes-Mac-mini".into() };
        let found = |status: &Status, named| choose(status, &known, std::slice::from_ref(&peer), named);
        let device = |name: &str, address: &str, os: &str, online, id: Option<Uuid>, peer| Device {
            name: name.into(),
            address: address.into(),
            os: os.into(),
            online,
            known: id.is_some(),
            id,
            peer,
        };
        assert_eq!(
            found(&status, true),
            [
                device("Alias", "alias.tail1.ts.net", "macos", true, Some(known[1].machine.id), None),
                device("DESKTOP-1", "desktop-1.tail1.ts.net", "windows", false, None, None),
                device("Paired", "paired.tail1.ts.net", "macos", true, Some(known[0].machine.id), None),
                device("Zoë’s Mac mini", "zos-mac-mini.tail1.ts.net", "macos", true, None, Some(peer.id)),
            ]
        );
        // By its address, "Bad" is one too.
        assert_eq!(found(&status, false)[2].address, "100.64.0.3");
    }
}
