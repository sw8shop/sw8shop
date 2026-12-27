//! Everything here stays on the loopback interface, and each test has its own port.

use super::*;
use std::{
    io,
    net::UdpSocket,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Instant,
};

/// The shortest time that mDNS allows.
const SHORT: Duration = Duration::from_secs(10);
const A: Uuid = Uuid::from_u128(0xa);
const B: Uuid = Uuid::from_u128(0xb);
const C: Uuid = Uuid::from_u128(0xc);

fn peer(id: Uuid, name: &str) -> Peer {
    Peer { id, name: name.into() }
}

fn port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Watched {
    discovery: Discovery,
    updates: mpsc::Receiver<Update>,
}

fn start(me: Peer, port: u16) -> Watched {
    let (tx, updates) = mpsc::channel();
    let discovery = Discovery::start_with(me, Network::Loopback { port }, SHORT, move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    Watched { discovery, updates }
}

impl Watched {
    /// The next change is exactly this list.
    fn sees(&self, peers: &[Peer]) -> Duration {
        let at = Instant::now();
        let update = self.updates.recv_timeout(Duration::from_secs(25)).expect("no change came");
        assert_eq!(update, Update::Peers(peers.to_vec()));
        at.elapsed()
    }
    fn sees_no_change(&self, time: Duration) {
        assert_eq!(self.updates.recv_timeout(time), Err(mpsc::RecvTimeoutError::Timeout));
    }
}

/// Another process with one instance: this test binary again, with only the test `other_process`.
struct Other(Child);

impl Other {
    fn start(me: &Peer, port: u16) -> Other {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["tests::other_process", "--exact"])
            .env("SW8_TEST_PEER", format!("{port} {} {}", me.id, me.name))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Other(child)
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn other_process() {
    let Ok(spec) = std::env::var("SW8_TEST_PEER") else { return };
    let mut spec = spec.splitn(3, ' ');
    let mut next = || spec.next().unwrap();
    let port = next().parse().unwrap();
    let id = next().parse().unwrap();
    let _running = start(peer(id, next()), port);
    // Ends with the test that started it.
    let _ = io::stdin().read_line(&mut String::new());
}

#[test]
fn two_instances_with_the_same_name_meet_and_part() {
    let port = port();
    let a = start(peer(A, "Studio"), port);
    assert_eq!(a.updates.recv_timeout(REPLY_WAIT), Ok(Update::Peers(vec![])));
    let b = start(peer(B, "Studio"), port);
    b.sees(&[]);
    // Never itself, and each one once.
    a.sees(&[peer(B, "Studio")]);
    b.sees(&[peer(A, "Studio")]);

    let c = start(peer(C, "another"), port);
    c.sees(&[]);
    a.sees(&[peer(C, "another"), peer(B, "Studio")]);

    // A goodbye does not wait for the expiry. The same computer can come back with a new name.
    let left = Instant::now();
    drop(b.discovery);
    assert_eq!(a.sees(&[peer(C, "another")]).max(left.elapsed()).as_secs() / 5, 0);
    let _b = start(peer(B, "Zoo"), port);
    a.sees(&[peer(C, "another"), peer(B, "Zoo")]);
}

/// The old record is still valid when the new one comes.
#[test]
fn a_crashed_peer_comes_back_at_once_with_another_name() {
    let port = port();
    let a = start(peer(A, "one"), port);
    a.sees(&[]);
    let b = Other::start(&peer(B, "two"), port);
    a.sees(&[peer(B, "two")]);
    drop(b);
    let _b = Other::start(&peer(B, "three"), port);
    let changed = a.sees(&[peer(B, "three")]);
    assert!(changed < Duration::from_secs(5), "{changed:?}");
    a.sees_no_change(SHORT + Duration::from_secs(2));
}

/// No broadcast by accident.
#[test]
fn only_the_normal_home_is_on_the_network() {
    let wanted = |wanted, normal| Network::wanted(wanted, normal).ok();
    assert_eq!(wanted(None, false), Some(None));
    assert_eq!(wanted(None, true), Some(Some(Network::Lan)));
    assert_eq!(wanted(Some("off"), true), Some(None));
    assert_eq!(wanted(Some("loopback:7"), true), Some(Some(Network::Loopback { port: 7 })));
    assert_eq!(wanted(Some("LAN"), true), None);
}

/// As with a bad wireless network: the packets of the peer get lost for a while, and neither side
/// notices a change of its own network. Without a goodbye the peer expires.
#[test]
fn a_peer_that_was_out_of_reach_comes_back() {
    let port = port();
    let a = start(peer(A, "one"), port);
    a.sees(&[]);
    let b = start(peer(B, "two"), port);
    let two = [peer(B, "two")];
    a.sees(&two);
    b.discovery.mdns.set_multicast_loop_v4(false).unwrap();
    let gone = a.sees(&[]);
    assert!(gone < SHORT + Duration::from_secs(2), "{gone:?}");
    b.discovery.mdns.set_multicast_loop_v4(true).unwrap();
    let back = a.sees(&two);
    assert!(back < SHORT + Duration::from_secs(2), "{back:?}");
}

#[test]
fn the_loopback_network_is_isolated() {
    let one = port();
    let a = start(peer(A, "one"), one);
    a.sees(&[]);
    let b = start(peer(B, "two"), port());
    b.sees(&[]);
    a.sees_no_change(Duration::from_secs(3));
    for port in [0, 5353] {
        assert!(Discovery::start(peer(A, "x"), Network::Loopback { port }, |_| {}).is_err());
    }
}

/// No update after the drop, also when a change comes at the same time.
#[test]
fn a_stopped_discovery_is_quiet() {
    let port = port();
    let a = start(peer(A, "one"), port);
    let _b = start(peer(B, "two"), port);
    drop(a.discovery);
    let before: Vec<_> = a.updates.try_iter().collect();
    assert!(!before.iter().any(|u| matches!(u, Update::Failed(_))), "{before:?}");
    assert_eq!(a.updates.recv_timeout(Duration::from_secs(1)), Err(mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn records_of_strangers() {
    let found = |label: &str, values: &[(&str, &str)]| {
        let info = ServiceInfo::new(SERVICE, label, "h.local.", "127.0.0.1", 0, values).unwrap();
        ServiceEvent::ServiceResolved(Box::new(info.as_resolved_service()))
    };
    let (a, b) = (A.to_string(), B.to_string());
    let mut records = BTreeMap::new();
    // This computer, no id, a wrong id.
    for values in [&[("id", a.as_str()), ("name", "me")][..], &[("name", "x")], &[("id", "x")]] {
        apply(&mut records, found("r", values), A);
    }
    assert!(records.is_empty());

    // One computer with two records counts once, until both are gone.
    for label in ["r1", "r2"] {
        apply(&mut records, found(label, &[("id", &b), ("name", "two")]), A);
    }
    assert_eq!(list(&records), [peer(B, "two")]);
    apply(&mut records, ServiceEvent::ServiceRemoved(SERVICE.into(), format!("r1.{SERVICE}")), A);
    assert_eq!(list(&records), [peer(B, "two")]);
    apply(&mut records, ServiceEvent::ServiceRemoved(SERVICE.into(), format!("r2.{SERVICE}")), A);
    assert!(list(&records).is_empty());

    for n in 0..2 * MAX_RECORDS {
        let id = Uuid::from_u128(1000 + n as u128).to_string();
        apply(&mut records, found(&format!("n{n}"), &[("id", &id)]), A);
    }
    assert_eq!(list(&records).len(), MAX_RECORDS);

    assert_eq!(clean(" Zoë's \u{1b}[31mMac\n\u{202e}x "), "Zoë's [31mMacx");
    assert_eq!(clean("\0\u{200b} "), "unnamed");
    assert!(record(&peer(A, &"🖥".repeat(500)), SHORT).is_ok());
    assert_eq!(clean(&"a".repeat(300)), "a".repeat(NAME_BYTES));
}
