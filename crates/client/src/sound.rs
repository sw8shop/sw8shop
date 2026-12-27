//! The sound of a call through the connection to its computer, for the time when no straight way stands. WebRTC
//! sends its packets to a socket of this computer, and they go through a connection of their own to the
//! daemon there, which passes them on to the other end of the call.

use crate::daemon::{self, Connect, Stop};
use std::{
    collections::VecDeque,
    io::{self, BufReader, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
use sw8_platform::UnixStream;
use sw8_protocol::{
    AgentId,
    client::Request,
    frame::{self, Frame, Kind},
    sound::{Got, Sound},
};
use uuid::Uuid;

/// The drop closes the socket and the connection.
pub(crate) struct Way(Arc<Ends>);

struct Ends {
    /// For IPv4 and for IPv6: WebRTC sends only between addresses of one kind, and a phone in a mobile network can
    /// have no other one than IPv6.
    sockets: Vec<UdpSocket>,
    stop: Stop,
    over: AtomicBool,
    senders: Mutex<Senders>,
}

impl Way {
    /// Returns at once: a thread logs in. `None`: the other end does not wait on its computer's 127.0.0.1, so
    /// the answer stays as it is. Otherwise the answer names the sockets here in its place, as the last choice.
    pub(crate) fn open(
        alone: Connect,
        agent: AgentId,
        id: Uuid,
        answer: &mut String,
    ) -> io::Result<Option<Way>> {
        if !answer.lines().any(is_local) {
            return Ok(None);
        }
        let mut sockets = vec![UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?];
        // A computer can have no IPv6.
        sockets.extend(UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)));
        let here = sockets.iter().map(UdpSocket::local_addr).collect::<io::Result<Vec<_>>>()?;
        *answer = with_addresses(answer, &here);
        let ends = Arc::new(Ends {
            sockets,
            stop: Stop::default(),
            over: AtomicBool::new(false),
            senders: Mutex::default(),
        });
        let way = Way(ends.clone());
        thread::Builder::new().name("call-sound".into()).spawn(move || {
            // Without this way a straight one can still stand, so an error ends nothing else.
            if let Ok(stream) = daemon::stream_until(&alone, &Request::CallSound { agent, id }, &ends.stop) {
                let _ = carry(&ends, stream);
            }
            ends.end();
        })?;
        Ok(Some(way))
    }
}

impl Drop for Way {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Ends {
    fn end(&self) {
        self.over.store(true, Ordering::Relaxed);
        self.stop.stop();
        // Wakes the threads that wait for a packet.
        for socket in &self.sockets {
            let _ = socket.local_addr().and_then(|at| socket.send_to(&[], at));
        }
    }
}

fn is_local(line: &str) -> bool {
    line.starts_with("a=candidate:") && line.split(' ').nth(4) == Some("127.0.0.1")
}

/// The page knows this way by the name `sw8`.
fn with_addresses(answer: &str, here: &[SocketAddr]) -> String {
    let ours = |at: &SocketAddr| format!("a=candidate:sw8 1 udp 1 {} {} typ host\r\n", at.ip(), at.port());
    let mut ours = Some(here.iter().map(ours).collect::<String>());
    let line = |line: &str| match is_local(line) {
        true => ours.take().unwrap_or_default(),
        false => format!("{line}\r\n"),
    };
    answer.lines().map(line).collect()
}

/// WebRTC tries the way from several sockets at the same time. The answer to a try counts only at the socket
/// that asked, and the other end sees one address for all.
#[derive(Default)]
struct Senders {
    tries: VecDeque<([u8; 12], SocketAddr)>,
    /// Of the newest packet, and of the newest one that is no try.
    last: Option<SocketAddr>,
    sound: Option<SocketAddr>,
}

/// More than all sockets ask in one round trip.
const TRIES: usize = 64;

/// The first byte of a STUN packet is 0 for a request and 1 for an answer, and its bytes 8 to 20 are its id.
fn stun(packet: &[u8]) -> Option<(bool, [u8; 12])> {
    let id = packet.get(8..20)?.try_into().ok()?;
    (packet[0] < 2).then_some((packet[0] == 1, id))
}

impl Senders {
    fn sent(&mut self, packet: &[u8], from: SocketAddr) {
        self.last = Some(from);
        match stun(packet) {
            None => self.sound = Some(from),
            Some((true, _)) => {}
            Some((false, id)) => {
                if self.tries.len() == TRIES {
                    self.tries.pop_front();
                }
                self.tries.push_back((id, from));
            }
        }
    }

    fn of(&self, packet: &[u8]) -> Option<SocketAddr> {
        let asked = match stun(packet) {
            Some((true, id)) => self.tries.iter().rfind(|(try_id, _)| *try_id == id).map(|(_, from)| *from),
            _ => None,
        };
        asked.or(self.sound).or(self.last)
    }
}

/// What goes to the daemon. Both threads write.
struct Out {
    stream: UnixStream,
    sound: Sound,
}

impl Out {
    fn write(&mut self) -> io::Result<()> {
        while let Some(payload) = self.sound.next(Instant::now()) {
            frame::write(&mut self.stream, &Frame { kind: Kind::Bytes, payload })?;
        }
        Ok(())
    }
}

/// Until one side ends.
fn carry(ends: &Arc<Ends>, stream: UnixStream) -> io::Result<()> {
    let out = Arc::new(Mutex::new(Out { stream: stream.try_clone()?, sound: Sound::default() }));
    for at in 0..ends.sockets.len() {
        let (ends, out) = (ends.clone(), out.clone());
        thread::Builder::new().name("call-sound-out".into()).spawn(move || {
            let _ = send(&ends, &ends.sockets[at], &out);
            ends.end();
        })?;
    }

    let mut stream = BufReader::new(stream);
    let (mut packets, mut told) = (0, 0);
    while let Some(frame) = frame::read(&mut stream)? {
        match frame.kind {
            Kind::Json => {
                let mut out = out.lock().unwrap();
                out.sound.got(frame.parse()?, Instant::now());
                out.write()?;
            }
            // A heartbeat.
            _ if frame.payload.is_empty() => {}
            _ => {
                packets += 1;
                let to = ends.senders.lock().unwrap().of(&frame.payload);
                let same = |s: &&UdpSocket| {
                    to.is_some_and(|to| s.local_addr().is_ok_and(|at| at.is_ipv4() == to.is_ipv4()))
                };
                if let (Some(to), Some(socket)) = (to, ends.sockets.iter().find(same)) {
                    // As in a network, a packet can get lost.
                    let _ = socket.send_to(&frame.payload, to);
                }
            }
        }
        if packets - told >= 5 || packets > told && stream.buffer().is_empty() {
            told = packets;
            frame::write(&mut out.lock().unwrap().stream, &Frame::json(&Got { packets }))?;
        }
    }
    Ok(())
}

fn send(ends: &Ends, socket: &UdpSocket, out: &Mutex<Out>) -> io::Result<()> {
    // Larger than any packet of WebRTC.
    let mut packet = [0; 2048];
    loop {
        let (len, from) = match socket.recv_from(&mut packet) {
            // On Windows: an earlier packet found nobody.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
            result => result?,
        };
        if ends.over.load(Ordering::Relaxed) {
            return Ok(());
        }
        if len == 0 {
            continue;
        }
        ends.senders.lock().unwrap().sent(&packet[..len], from);
        let mut out = out.lock().unwrap();
        out.sound.push(packet[..len].into());
        out.write()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use sw8_protocol::client::{Hello, Reply};

    #[test]
    fn each_try_gets_its_answer_and_the_end_closes_all() {
        let (client, mut daemon) = UnixStream::pair().unwrap();
        daemon.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let client = Mutex::new(Some(client));
        let alone: Connect = Arc::new(move || Ok(client.lock().unwrap().take().unwrap()));

        let codex = "v=0\r\na=candidate:1 1 udp 9 1.2.3.4 5 typ host\r\n";
        let mut answer = codex.to_string();
        let (agent, id) = (AgentId::nil(), Uuid::nil());
        assert!(Way::open(alone.clone(), agent, id, &mut answer).unwrap().is_none());
        assert_eq!(answer, codex);

        answer += "a=candidate:2 1 udp 8 127.0.0.1 6 typ host\r\na=end-of-candidates\r\n";
        let way = Way::open(alone, agent, id, &mut answer).unwrap().unwrap();
        let ports = [0, 1].map(|n: usize| way.0.sockets[n].local_addr().unwrap().port());
        let ours = format!(
            "a=candidate:sw8 1 udp 1 127.0.0.1 {} typ host\r\na=candidate:sw8 1 udp 1 ::1 {} typ host\r\n",
            ports[0], ports[1]
        );
        assert_eq!(answer, format!("{codex}{ours}a=end-of-candidates\r\n"));

        let read = |daemon: &mut UnixStream| frame::read(daemon).unwrap().unwrap();
        let write = |daemon: &mut UnixStream, frame: Frame| frame::write(daemon, &frame).unwrap();
        let packet = |payload: &[u8]| Frame { kind: Kind::Bytes, payload: payload.into() };
        read(&mut daemon).parse::<Hello>().unwrap();
        write(&mut daemon, Frame::json(&Reply::Done));
        assert_eq!(read(&mut daemon).parse::<Request>().unwrap(), Request::CallSound { agent, id });
        write(&mut daemon, Frame::json(&Reply::Done));

        // Two sockets try at the same time, and the answers come later.
        let sockets = [0, 1].map(|n| {
            let host = ["127.0.0.1", "::1"][usize::from(n)];
            let socket = UdpSocket::bind((host, 0)).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            socket.connect((host, ports[usize::from(n)])).unwrap();
            socket.send(&[[0; 8], [n; 8], [n; 8]].concat()).unwrap();
            assert_eq!(read(&mut daemon).payload[8], n);
            socket
        });
        for (n, socket) in [0, 1].into_iter().zip(&sockets) {
            let answer = [[1; 8], [n; 8], [n; 8]].concat();
            write(&mut daemon, packet(&[]));
            write(&mut daemon, packet(&answer));
            let mut got = [0; 64];
            let len = socket.recv(&mut got).unwrap();
            assert_eq!(got[..len], answer);
            assert_eq!(read(&mut daemon).parse::<Got>().unwrap(), Got { packets: u64::from(n) + 1 });
        }

        drop(way);
        assert_eq!(frame::read(&mut daemon).unwrap(), None);
    }
}
