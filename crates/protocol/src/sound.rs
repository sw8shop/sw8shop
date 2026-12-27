//! The packets of a call on a connection to the daemon, after `Request::CallSound`. A connection loses nothing,
//! so in a slow network it would hold ever more old sound. `Sound` keeps that short for the side that writes.

use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// A `Json` frame of the side that reads: the number of packets that it got since the start. It sends one when
/// it has read all that came, at the latest after 5 packets.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Got {
    pub packets: u64,
}

/// Of one packet of a voice.
const PACKET: Duration = Duration::from_millis(20);
/// Together 0.3 s of sound, which the way may hold beyond one round trip.
const MOST_AHEAD: u64 = 12;
const MOST_WAITING: usize = 3;

/// The packets that one side wants to write. All of it is about time, so nothing of it goes to a disk or a log.
#[derive(Default)]
pub struct Sound {
    waiting: VecDeque<Vec<u8>>,
    sent: u64,
    got: u64,
    /// When each packet without an answer went out.
    times: VecDeque<Instant>,
    /// The shortest one: a longer one is the lag itself.
    round: Option<Duration>,
}

impl Sound {
    /// A new packet. The oldest that waits goes when there are too many.
    pub fn push(&mut self, packet: Vec<u8>) {
        if self.waiting.len() == MOST_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(packet);
    }

    /// The packet to write now, if the way has room for one. Ask again after `push` and `got`.
    pub fn next(&mut self, now: Instant) -> Option<Vec<u8>> {
        let round = self.round.map_or(0, |round| round.as_millis() / PACKET.as_millis());
        if self.sent - self.got >= MOST_AHEAD + round as u64 {
            return None;
        }
        let packet = self.waiting.pop_front()?;
        self.sent += 1;
        self.times.push_back(now);
        Some(packet)
    }

    pub fn got(&mut self, got: Got, now: Instant) {
        // The number comes from the other computer.
        let packets = got.packets.clamp(self.got, self.sent);
        let answered = self.times.drain(..(packets - self.got) as usize).next_back();
        if let Some(time) = answered {
            let round = now.duration_since(time);
            self.round = Some(self.round.map_or(round, |shortest| shortest.min(round)));
        }
        self.got = packets;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_way_that_stands_still_holds_little_and_goes_on_with_the_newest() {
        let (mut sound, start) = (Sound::default(), Instant::now());
        let mut written = vec![];
        for n in 0..100 {
            sound.push(vec![n]);
            written.extend(sound.next(start));
        }
        assert_eq!(written, (0..12).map(|n| vec![n]).collect::<Vec<_>>());

        // All arrive. A round trip of 100 ms is room for five more.
        sound.got(Got { packets: 12 }, start + Duration::from_millis(100));
        assert_eq!(sound.next(start), Some(vec![97]));
        let more = (0..100).filter(|n| {
            sound.push(vec![*n]);
            sound.next(start).is_some()
        });
        assert_eq!(more.count(), 16);

        // Nonsense from the other side changes nothing.
        sound.got(Got { packets: u64::MAX }, start);
        sound.got(Got { packets: 0 }, start);
        assert!(sound.next(start).is_some());
    }
}
