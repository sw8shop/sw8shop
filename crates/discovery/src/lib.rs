//! Finds other computers that run sw8shop on the same local network, with mDNS.
//!
//! A record has an id and a display name. Both are claims: anybody on the network can send any record.
//! A peer in the list has proven nothing and gets no access. This crate listens only for mDNS, and it
//! connects to nobody.

use mdns_sd::{DaemonStatus, IfKind, Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use sw8_protocol::{Home, client::Peer};
use uuid::Uuid;

const SERVICE: &str = "_sw8shop._tcp.local.";
/// A peer that vanished without a goodbye is gone after this time.
const EXPIRY: Duration = Duration::from_secs(60);
const REPLY_WAIT: Duration = Duration::from_secs(5);
/// Bytes of a display name: one TXT entry has at most 255 bytes, `name=` included.
const NAME_BYTES: usize = 250;
/// Somebody on the network can invent records without end.
const MAX_RECORDS: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// The complete list, sorted by name. It is empty at the start and when the last peer left.
    Peers(Vec<Peer>),
    /// The search ended by itself. No other update follows.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// The real network, on the port of mDNS.
    Lan,
    /// For tests and development: nothing leaves this computer. Only instances with the same mDNS port
    /// see each other. Port 5353 is refused, because other programs listen there.
    Loopback { port: u16 },
}

impl Network {
    /// `SW8SHOP_DISCOVERY`: `lan`, `off` or `loopback:<udp port>`. Without it only the normal home of a
    /// user is on the network, so a test or a second instance never sends anything by accident.
    pub fn from_env(home: &Home) -> Result<Option<Network>, Error> {
        let wanted = std::env::var_os("SW8SHOP_DISCOVERY");
        Network::wanted(wanted.as_ref().map(|w| w.to_string_lossy()).as_deref(), home.is_usual())
    }

    fn wanted(wanted: Option<&str>, normal: bool) -> Result<Option<Network>, Error> {
        match wanted {
            None => Ok(normal.then_some(Network::Lan)),
            Some("lan") => Ok(Some(Network::Lan)),
            Some("off") => Ok(None),
            Some(other) => match other.strip_prefix("loopback:").map(str::parse) {
                Some(Ok(port)) => Ok(Some(Network::Loopback { port })),
                _ => Err(Error("SW8SHOP_DISCOVERY can be lan, off or loopback:<udp port>".into())),
            },
        }
    }
}

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<mdns_sd::Error> for Error {
    fn from(e: mdns_sd::Error) -> Error {
        Error(format!("mDNS: {e}"))
    }
}

/// Announces this computer and watches for others, until it is dropped.
pub struct Discovery {
    mdns: ServiceDaemon,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Discovery {
    /// `on_change` runs on a thread of its own, at first with an empty list. It must not drop this
    /// `Discovery`, because the drop waits for it.
    pub fn start(
        me: Peer,
        network: Network,
        on_change: impl FnMut(Update) + Send + 'static,
    ) -> Result<Discovery, Error> {
        Self::start_with(me, network, EXPIRY, on_change)
    }

    fn start_with(
        me: Peer,
        network: Network,
        expiry: Duration,
        mut on_change: impl FnMut(Update) + Send + 'static,
    ) -> Result<Discovery, Error> {
        let mdns = match network {
            Network::Lan => ServiceDaemon::new()?,
            Network::Loopback { port } => only_loopback(port)?,
        };
        // From here on a drop ends the thread of mDNS, also after an error.
        let mut this = Discovery { mdns, stop: Arc::default(), thread: None };
        this.mdns.register(record(&me, expiry)?)?;
        let events = this.mdns.browse(SERVICE)?;
        let stop = this.stop.clone();
        let watch = move || {
            let mut tell = |update| {
                if !stop.load(Ordering::SeqCst) {
                    on_change(update);
                }
            };
            watch(&events, me.id, &mut tell);
            // Does nothing after a stop.
            tell(Update::Failed("the search for other computers ended unexpectedly".into()));
        };
        let thread = thread::Builder::new().name("discovery".into()).spawn(watch);
        this.thread = Some(thread.map_err(|e| Error(format!("cannot start a thread: {e}")))?);
        Ok(this)
    }
}

impl Drop for Discovery {
    /// Says goodbye to the others. No update comes after this.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // `Again`: its queue is full for a moment.
        while let Err(mdns_sd::Error::Again) = self.mdns.shutdown().map(|done| done.recv_timeout(REPLY_WAIT))
        {
            thread::sleep(Duration::from_millis(10));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn only_loopback(port: u16) -> Result<ServiceDaemon, Error> {
    if port == mdns_sd::MDNS_PORT || port == 0 {
        return Err(Error(format!("port {port} is not allowed on the loopback network")));
    }
    let mdns = ServiceDaemon::new_with_port(port)?;
    mdns.disable_interface(IfKind::All)?;
    mdns.enable_interface(IfKind::LoopbackV4)?;
    // Nothing was sent yet. Do not trust the filter: a mistake would announce to the real network.
    let status = mdns.status()?.recv_timeout(REPLY_WAIT);
    let isolated = match &status {
        Ok(DaemonStatus::Running(state)) => {
            let mut addrs = state
                .enabled_intfs()
                .iter()
                .flat_map(|i| [i.ipv4(), i.ipv6()])
                .flatten()
                .flat_map(|m| m.addrs())
                .peekable();
            addrs.peek().is_some() && addrs.all(|a| a.is_loopback())
        }
        _ => false,
    };
    if !isolated {
        let _ = mdns.shutdown();
        return Err(Error(format!("cannot use only the loopback network: {status:?}")));
    }
    Ok(mdns)
}

/// The id is also the name of the record and of the host, so equal display names do not collide and
/// the name of the computer in its system settings stays private.
fn record(me: &Peer, expiry: Duration) -> Result<ServiceInfo, Error> {
    let id = me.id.to_string();
    let values = [("id", id.clone()), ("name", clean(&me.name))];
    let mut info = ServiceInfo::new(SERVICE, &id, &format!("sw8shop-{id}.local."), "", 0, &values[..])?
        .enable_addr_auto();
    // The id is unique. A probe would only delay a restart.
    info.set_requires_probe(false);
    info.set_host_ttl(expiry.as_secs() as u32)?;
    info.set_other_ttl(expiry.as_secs() as u32)?;
    Ok(info)
}

/// Returns when mDNS ended. To renew the record of this computer, mDNS asks the whole network in
/// time, and that also finds a peer that was out of reach.
fn watch(events: &Receiver<ServiceEvent>, me: Uuid, tell: &mut impl FnMut(Update)) {
    // By record and not by id: after a quick restart the old record can end after the new one came.
    let mut records = BTreeMap::new();
    let mut last = vec![];
    tell(Update::Peers(vec![]));
    for event in events.iter() {
        apply(&mut records, event, me);
        let peers = list(&records);
        if peers != last {
            last = peers.clone();
            tell(Update::Peers(peers));
        }
    }
}

fn apply(records: &mut BTreeMap<String, Peer>, event: ServiceEvent, me: Uuid) {
    match event {
        ServiceEvent::ServiceResolved(found) => {
            let text = |key| found.get_property_val_str(key).unwrap_or_default();
            match text("id").parse() {
                Ok(id) if id != me => {
                    if records.len() < MAX_RECORDS || records.contains_key(&found.fullname) {
                        let peer = Peer { id, name: clean(text("name")) };
                        records.insert(found.fullname.clone(), peer);
                    }
                }
                // This computer, or not a record of sw8shop.
                _ => drop(records.remove(&found.fullname)),
            }
        }
        ServiceEvent::ServiceRemoved(_, fullname) => drop(records.remove(&fullname)),
        _ => {}
    }
}

/// Each id once. If several records have it, the last one by name counts.
fn list(records: &BTreeMap<String, Peer>) -> Vec<Peer> {
    let by_id: BTreeMap<Uuid, &Peer> = records.values().map(|p| (p.id, p)).collect();
    let mut peers: Vec<Peer> = by_id.into_values().cloned().collect();
    peers.sort_by_key(|p| p.name.to_lowercase());
    peers
}

/// One line that is safe to show. The characters that are removed can reorder or hide other text.
fn clean(name: &str) -> String {
    let hidden = |c: char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let name: String = name.chars().filter(|c| !c.is_control() && !hidden(*c)).collect();
    match name[..name.floor_char_boundary(NAME_BYTES)].trim() {
        "" => "unnamed".into(),
        name => name.into(),
    }
}

#[cfg(test)]
mod tests;
