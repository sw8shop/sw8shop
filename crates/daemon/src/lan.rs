//! Announces this computer on the LAN and keeps the list of the others, also without a window.

use crate::{Daemon, Result};
use std::sync::Arc;
use sw8_discovery::{Discovery, Network, Update};
use sw8_protocol::{client::Peer, local_id};

const OFF: &str = "discovery-off";

impl Daemon {
    pub fn discovery(&self) -> bool {
        !self.home.0.join(OFF).exists()
    }

    /// See `Request::Discovery`. Blocks for a moment.
    pub fn set_discovery(self: &Arc<Self>, on: bool) -> Result<()> {
        self.turn(OFF, on)?;
        self.look_around();
        Ok(())
    }

    /// Begins or ends the discovery, as the user chose. Blocks for a moment.
    pub fn look_around(self: &Arc<Self>) {
        let mut lan = self.lan.lock().unwrap();
        if !self.discovery() {
            // The drop says goodbye.
            *lan = None;
            self.peers.lock().unwrap().clear();
        } else if lan.is_none() {
            *lan = start(self);
        }
    }
}

/// Without a network the daemon works on.
fn start(daemon: &Arc<Daemon>) -> Option<Discovery> {
    let start = || -> std::result::Result<_, Box<dyn std::error::Error>> {
        let Some(network) = Network::from_env(&daemon.home)? else { return Ok(None) };
        let id = local_id(&daemon.home.instance_id())?;
        let me = Peer { id, name: sw8_platform::hostname()? };
        let daemon = Arc::downgrade(daemon);
        Ok(Some(Discovery::start(me, network, move |update| {
            let Some(daemon) = daemon.upgrade() else { return };
            *daemon.peers.lock().unwrap() = match update {
                Update::Peers(peers) => peers,
                Update::Failed(error) => {
                    eprintln!("LAN discovery: {error}");
                    vec![]
                }
            };
        })?))
    };
    start().unwrap_or_else(|e| {
        eprintln!("LAN discovery: {e}");
        None
    })
}
