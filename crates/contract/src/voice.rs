//! From version 11, with `calls` under `[dictation]`, a sentence about where the sound goes: the addon gives a
//! voice to every agent of the project that has a chat and no calls of its own. It knows no provider. The
//! same program `run` does it, beside the recordings: it reads `In` lines also while it works, and writes `Out`
//! lines in any order. sw8shop does not end it while a call is on.
//!
//! The program is the other end of the client's WebRTC connection, but it opens no network socket, because a
//! firewall knows sw8shop and not each version of an addon. A process of sw8shop holds the UDP sockets and
//! passes each packet on, unread, through the Unix socket `CallStart::socket`. The program connects to it once.
//! Each packet, in both directions, is one frame, with numbers in big endian:
//!
//! | bytes | |
//! |---|---|
//! | 2 | the length of the packet |
//! | 16 + 2 | IP address and port of the other side, IPv4 as an IPv4-mapped IPv6 address |
//! | 16 + 2 | the same of this computer's side, one of `CallStart::addresses` |
//! | length | the packet |
//!
//! Anybody can send to such a socket, so the program takes only what proves the keys of its connection. That
//! can come from an address that the offer does not name. The one who writes drops its oldest packets when the
//! other one is slow: late sound is worse than lost sound.

use crate::dictation::{Done, Recorded, Said};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum In {
    Recorded(Recorded),
    /// The user calls. The program answers with `CallAnswer` within 10 s. The same `id` again: the client lost
    /// the sound, so the old connection ends and the call goes on with this offer and this socket. The offer
    /// and the answer have keys: they never go into a log, a file or a text for the user.
    CallStart {
        id: Uuid,
        /// The client's SDP with all its ICE candidates.
        offer: String,
        socket: PathBuf,
        /// The open UDP sockets, for the candidates of the answer. The one on 127.0.0.1 is for a client on this
        /// computer, and for one that brings its packets through its connection to the daemon.
        addresses: Vec<SocketAddr>,
        /// As in `Recorded`.
        #[serde(default)]
        chat: Vec<Said>,
    },
    /// Close all of it at once. No answer.
    CallEnd {
        id: Uuid,
    },
    /// The next piece of what the agent writes, in Markdown. `turn` goes up with each message of the user, so a
    /// piece of a lower one belongs to an old answer.
    CallText {
        id: Uuid,
        turn: u64,
        text: String,
    },
    CallTurn {
        id: Uuid,
        turn: u64,
        state: Turn,
        /// Why it failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The agent asks something that the user answers in sw8shop, also at the start of the call if it waits
    /// already. What it asks stays out: it can be an approval.
    CallWaits {
        id: Uuid,
        question: String,
    },
    CallAnswered {
        id: Uuid,
        question: String,
    },
    /// A line of a later version.
    #[serde(other)]
    Other,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    Working,
    Done,
    Failed,
    Stopped,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Out {
    Done(Done),
    CallAnswer {
        id: Uuid,
        /// The SDP.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        /// Why there is none, for the user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        /// For the agent, in front of the first spoken message: that the user hears its answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spoken: Option<String>,
        /// For the agent, in front of the first message after the call: that the user reads again. Not at the
        /// end of the call, because a message starts a turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        written: Option<String>,
    },
    /// What the user said. It is a message to the agent, and `ChatItem::spoken` marks it.
    CallSaid {
        id: Uuid,
        text: String,
        /// For the agent, in front of the message, such as how far the user heard the answer that they
        /// interrupted. The chat does not show it, nor `spoken` and `written`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The user only paused, and the last `CallSaid` was not all of it. sw8shop stops the turn if the agent has
    /// used no tool in it, and sends `both` if the agent had not taken the first part yet, else `text`.
    CallMore {
        id: Uuid,
        /// The new part.
        text: String,
        /// The first part and the new one as one message.
        both: String,
        /// As in `CallSaid`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The program cannot go on with the call. sw8shop ends it, with this for the user.
    CallFailed {
        id: Uuid,
        reason: String,
    },
    /// A line of a later version.
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program of version 9 or 10 reads the same line for a recording.
    #[test]
    fn a_recording_is_the_line_of_the_earlier_versions() {
        let recorded = Recorded { id: Uuid::nil(), path: "/a.wav".into(), chat: vec![] };
        let line = serde_json::to_string(&In::Recorded(recorded)).unwrap();
        assert_eq!(serde_json::from_str::<Recorded>(&line).unwrap().id, Uuid::nil());
    }
}
