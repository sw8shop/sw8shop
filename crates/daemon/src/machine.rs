//! The index of machines: the other computers that the user reaches from this one with `ssh`, in
//! `machines.json` of the sw8shop folder. Only the daemon writes it, so a window, the CLI and an addon
//! never overwrite each other.

use crate::{Daemon, Result, at, devices::same_name, internal};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    process::Stdio,
    time::Duration,
};
use sw8_peer::{SshTarget, meet, public_key};
use sw8_platform::Private;
use sw8_protocol::{
    client::{Connect, Error, ErrorCode, MOST_HOSTS, Machine, MachineKind, is_host},
    local_id,
};
use tokio::{process::Command, time::timeout};
use uuid::Uuid;

/// A name from another computer, for one line of a list.
fn label(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
    Some(name.trim().to_owned()).filter(|name| !name.is_empty())
}

/// The keys that `known_hosts` has for an SSH target, also under a hashed name.
async fn host_keys_of(ssh: &str) -> Result<Vec<String>> {
    let file = sw8_platform::ssh_folder().map_err(internal)?.join("known_hosts");
    let Ok(ssh) = SshTarget::new(ssh) else { return Ok(vec![]) };
    let host = tokio::task::spawn_blocking(move || ssh.known_as()).await.map_err(internal)?;
    // On Windows ssh-keygen can hang when the file is missing.
    let Some(host) = host.filter(|_| file.exists()) else { return Ok(vec![]) };
    let mut find = Command::from(sw8_platform::system("ssh-keygen"));
    find.args(["-F", &host, "-f"]).arg(file).stdin(Stdio::null()).kill_on_drop(true);
    let found = timeout(Duration::from_secs(15), find.output()).await;
    let found = found.map_err(|_| internal("ssh-keygen did not read known_hosts in time"))?;
    let text = found.map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default();
    let key = |line: &str| public_key(line.split_once(' ')?.1);
    Ok(text.lines().filter(|line| !line.starts_with(['#', '@'])).filter_map(key).collect())
}

impl Daemon {
    /// See `MachineList`. A damaged file is an error and stays as it is.
    pub fn machines(&self) -> Result<Vec<Machine>> {
        let file = self.home.machines();
        match fs::read(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            text => serde_json::from_slice(&text.map_err(|e| at(&file, e))?).map_err(|e| at(&file, e.into())),
        }
    }

    /// See `MachineAdd`. `sw8shop`: the instance that answered there, see `MachineConnect`.
    pub fn add_machine(&self, ssh: &str, name: Option<String>, sw8shop: Option<Uuid>) -> Result<Machine> {
        let invalid = |text: String| Error::new(ErrorCode::InvalidRequest, text);
        // An addon and the window put it into an ssh command.
        let ssh = SshTarget::new(ssh).map_err(invalid)?.as_str().to_owned();
        if sw8shop.is_some() && sw8shop == local_id(&self.home.instance_id()).ok() {
            return Err(invalid(format!("{ssh} is this computer itself. Nothing was saved.")));
        }
        let _one = self.machine_file.lock().unwrap();
        let mut all = self.machines()?;
        let same = |m: &Machine| m.ssh == ssh || Some(m.id) == sw8shop;
        let known = all.iter().find(|m| Some(m.id) == sw8shop).cloned();
        let old = known.clone().or_else(|| all.iter().find(|m| same(m)).cloned());
        let machine = match (sw8shop, old) {
            (None, Some(old)) => old,
            (id, old) => {
                // Those of another computer at the same address are wrong for this one.
                let (told, hosts) = known.map_or_else(Default::default, |known| (known.called, known.hosts));
                Machine {
                    id: id.unwrap_or_else(Uuid::new_v4),
                    ssh: ssh.clone(),
                    name: old.map_or(name, |old| old.name),
                    called: told,
                    hosts,
                    kind: if id.is_some() { MachineKind::RemoteSw8shop } else { MachineKind::SshHost },
                }
            }
        };
        all.retain(|m| !same(m));
        all.push(machine.clone());
        self.write_machines(all)?;
        Ok(machine)
    }

    /// See `MachineConnect`.
    pub async fn connect_machine(&self, target: &str, expects: Option<Uuid>) -> Result<Connect> {
        let invalid = |text: String| Error::new(ErrorCode::InvalidRequest, text);
        let ssh = SshTarget::new(target).map_err(invalid)?;
        let target = ssh.as_str().to_owned();
        let met = tokio::task::spawn_blocking(move || meet(ssh, expects)).await.map_err(internal)?;
        let id = match met {
            Ok(id) => id,
            Err((_, Some(missing))) => return Ok(Connect::Missing(*missing)),
            Err((error, None)) => return Err(invalid(format!("{target}: {error}"))),
        };
        self.check_same_computer(id, &target).await?;
        Ok(Connect::Done { machine: self.add_machine(&target, None, Some(id))? })
    }

    /// An id is only what a computer says about itself. One that the index has goes to another address only when
    /// the computer there has a host key of the known one.
    async fn check_same_computer(&self, id: Uuid, ssh: &str) -> Result<()> {
        let old = self.machines()?.into_iter().find(|m| m.id == id && m.kind == MachineKind::RemoteSw8shop);
        let Some(old) = old.filter(|old| old.ssh != ssh) else { return Ok(()) };
        let (before, now) = (host_keys_of(&old.ssh).await?, host_keys_of(ssh).await?);
        if now.iter().any(|key| before.contains(key)) {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "Stopped before anything changed: {ssh} says that it is {}, which the list has at {}, but its host \
                 key does not prove it. Another computer may answer there. If it is the same one with a new host \
                 key, take it out of the list first: sw8shop machine remove {id}",
                old.shown(),
                old.ssh
            ),
        ))
    }

    /// See `MachineRename`.
    pub fn rename_machine(&self, id: Uuid, name: Option<String>) -> Result<Machine> {
        self.change_machine(id, |machine| {
            machine.name = name.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty());
        })
    }

    /// See `MachineReach`.
    pub fn reach_machine(&self, id: Uuid, name: &str, hosts: Vec<String>) -> Result<Machine> {
        if let Some(wrong) = hosts.iter().find(|host| !is_host(host)) {
            return Err(Error::new(ErrorCode::InvalidRequest, format!("{wrong:?} is not a host")));
        }
        self.change_machine(id, |machine| {
            machine.hosts = hosts.into_iter().take(MOST_HOSTS).collect();
            machine.called = label(name);
            if let (Some(name), Some(called)) = (&machine.name, &machine.called)
                && same_name(name, called)
            {
                machine.name = None;
            }
        })
    }

    fn change_machine(&self, id: Uuid, change: impl FnOnce(&mut Machine)) -> Result<Machine> {
        let _one = self.machine_file.lock().unwrap();
        let mut all = self.machines()?;
        let found = all.iter_mut().find(|m| m.id == id);
        let machine = found.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no machine {id}")))?;
        change(machine);
        let changed = machine.clone();
        self.write_machines(all)?;
        Ok(changed)
    }

    /// See `MachineRemove`.
    pub fn remove_machine(&self, id: Uuid) -> Result<()> {
        let _one = self.machine_file.lock().unwrap();
        let mut all = self.machines()?;
        all.retain(|m| m.id != id);
        self.write_machines(all)
    }

    /// All or nothing, also after a crash. Only the user can read it.
    fn write_machines(&self, mut all: Vec<Machine>) -> Result<()> {
        all.sort_by(|a, b| a.ssh.cmp(&b.ssh));
        let file = self.home.machines();
        let new = file.with_extension("new");
        let write = || {
            let mut out = OpenOptions::new().write(true).create(true).truncate(true).private().open(&new)?;
            serde_json::to_writer_pretty(&mut out, &all)?;
            out.flush()?;
            out.sync_all()?;
            fs::rename(&new, &file)
        };
        write().map_err(|e: io::Error| at(&file, e))
    }
}
