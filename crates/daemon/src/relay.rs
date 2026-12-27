//! `sw8shop daemon relay SOCKET`: holds the UDP sockets of one call and passes each packet on, unread, between
//! them and the program of the voice, as `sw8_contract::voice` says. The daemon starts it for a call, and it
//! ends with its stdin, so also when the daemon dies.
//!
//! It is a process of its own for two reasons. The firewall of macOS counts a program under the app that
//! started it, so this one gives that up and always counts as sw8shop. If the daemon did that, all agents
//! would lose the permissions of that app, such as those for folders. And nothing else here can hold up the
//! sound.

use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{IpAddr, Ipv6Addr, SocketAddr, UdpSocket},
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};
use sw8_discovery::Network;
use sw8_platform::{UnixListener, UnixStream};
use sw8_protocol::Home;

const HEAD: usize = 2 + 18 + 18;
/// About half a second of sound. Older packets would only make it late.
const MOST_WAITING: usize = 50;

pub fn run(home: &Home, socket: &Path) -> io::Result<()> {
    // A test or a second instance opens nothing on the network, as for discovery. It also stays under its
    // starter, because macOS asks the user before a program that counts as itself reads a folder such as
    // Documents, where a checkout can be.
    let network = matches!(Network::from_env(home).map_err(io::Error::other)?, Some(Network::Lan));
    if network {
        sw8_platform::count_as_itself()?;
    }
    let sockets: Vec<Arc<UdpSocket>> = addresses(network)?
        .into_iter()
        .filter_map(|ip| UdpSocket::bind((ip, 0)).ok())
        .map(Arc::new)
        .collect();
    let open = sockets.iter().map(|s| s.local_addr()).collect::<io::Result<Vec<_>>>()?;
    let listener = UnixListener::bind(socket)?;
    println!("{}", serde_json::to_string(&open)?);
    let file = socket.to_owned();
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        let _ = std::fs::remove_file(file);
        std::process::exit(0);
    });
    let (program, _) = listener.accept()?;
    let _ = std::fs::remove_file(socket);
    pass(program, sockets)
}

/// 127.0.0.1, for a client on this computer and for packets that come through its connection to the daemon, and
/// those that another device can reach. An address of one link only would need its network card's name too.
fn addresses(network: bool) -> io::Result<Vec<IpAddr>> {
    let mut all = vec![IpAddr::from([127, 0, 0, 1])];
    if network {
        let cards = if_addrs::get_if_addrs()?.into_iter();
        all.extend(cards.filter(|card| !card.is_loopback() && !card.is_link_local()).map(|card| card.ip()));
    }
    Ok(all)
}

/// The newest packets for the program.
#[derive(Default)]
struct Waiting {
    packets: Mutex<VecDeque<Vec<u8>>>,
    new: Condvar,
}

fn pass(program: UnixStream, sockets: Vec<Arc<UdpSocket>>) -> io::Result<()> {
    let waiting = Arc::new(Waiting::default());
    for socket in &sockets {
        let (socket, waiting) = (socket.clone(), waiting.clone());
        let here = socket.local_addr()?;
        thread::spawn(move || {
            let mut packet = vec![0; 1 << 16];
            loop {
                // Windows reports here that an earlier packet did not arrive. The next one still can.
                let Ok((length, there)) = socket.recv_from(&mut packet) else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let mut packets = waiting.packets.lock().unwrap();
                if packets.len() == MOST_WAITING {
                    packets.pop_front();
                }
                packets.push_back(frame(there, here, &packet[..length]));
                waiting.new.notify_one();
            }
        });
    }
    let mut to = program.try_clone()?;
    thread::spawn(move || {
        loop {
            let next = waiting.new.wait_while(waiting.packets.lock().unwrap(), |all| all.is_empty());
            let Some(next) = next.unwrap().pop_front() else { continue };
            if to.write_all(&next).is_err() {
                return;
            }
        }
    });
    let mut from = io::BufReader::new(program);
    let mut packet = vec![0; 1 << 16];
    loop {
        let mut head = [0; HEAD];
        // The program ended or closed the call.
        if from.read_exact(&mut head).is_err() {
            return Ok(());
        }
        let length = u16::from_be_bytes([head[0], head[1]]) as usize;
        from.read_exact(&mut packet[..length])?;
        let (there, here) = (address(&head[2..20]), address(&head[20..]));
        if let Some(socket) = sockets.iter().find(|s| s.local_addr().is_ok_and(|open| open == here)) {
            // A network that is gone for a moment loses packets, as any network does.
            let _ = socket.send_to(&packet[..length], there);
        }
    }
}

fn frame(there: SocketAddr, here: SocketAddr, packet: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEAD + packet.len());
    frame.extend((packet.len() as u16).to_be_bytes());
    for address in [there, here] {
        let ip = match address.ip() {
            IpAddr::V4(ip) => ip.to_ipv6_mapped(),
            IpAddr::V6(ip) => ip,
        };
        frame.extend(ip.octets());
        frame.extend(address.port().to_be_bytes());
    }
    frame.extend(packet);
    frame
}

/// Of the 18 bytes in a frame.
fn address(bytes: &[u8]) -> SocketAddr {
    let mut ip = [0; 16];
    ip.copy_from_slice(&bytes[..16]);
    SocketAddr::new(Ipv6Addr::from(ip).to_canonical(), u16::from_be_bytes([bytes[16], bytes[17]]))
}
