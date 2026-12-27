//! Two daemons find each other without any window, on the loopback network only.

use std::net::UdpSocket;
use sw8_protocol::{
    client::{Hello, Peer, Reply, Request},
    local_id,
};
use sw8_tests::{Instance, Wire, wait_for};

#[test]
fn daemons_find_each_other_without_a_window() {
    let port = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let network = format!("loopback:{port}");
    let start = |network: &str| {
        let sw8 = Instance::new();
        let out = sw8.command(&["project", "ls"]).env("SW8SHOP_DISCOVERY", network).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        sw8
    };
    let peers = |sw8: &Instance| -> Vec<Peer> {
        let mut wire = Wire::connect(&sw8.home().daemon_socket());
        wire.send(&Hello::default());
        assert!(matches!(wire.message(), Reply::Daemon(_)));
        wire.send(&Request::Peers);
        let Reply::Peers(peers) = wire.message() else { panic!() };
        peers
    };
    let (a, b, off) = (start(&network), start(&network), start("off"));
    for (one, other) in [(&a, &b), (&b, &a)] {
        let found = wait_for("the other daemon", || peers(one).pop());
        assert_eq!(found.id, local_id(&other.home().instance_id()).unwrap());
        assert!(one.ok(&["machine", "find"]).contains(&format!("{0}.local  local network  {0}", found.name)));
        assert_eq!(peers(one).len(), 1);
    }
    assert_eq!(b.ok(&["settings", "discovery", "off"]), "off\n");
    wait_for("its goodbye", || peers(&a).is_empty().then_some(()));
    assert!(peers(&b).is_empty());
    b.ok(&["settings", "discovery", "on"]);
    wait_for("its return", || peers(&a).pop().and(peers(&b).pop()));
    b.ok(&["daemon", "stop"]);
    wait_for("its goodbye at the end", || peers(&a).is_empty().then_some(()));
    assert!(peers(&off).is_empty() && !off.home().instance_id().exists());
}
