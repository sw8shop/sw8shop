//! A raw connection to a daemon. It can do what a correct client never does.

use crate::{DEADLINE, wait_for};
use serde::{Serialize, de::DeserializeOwned};
use std::{io, path::Path, time::Instant};
use sw8_platform::UnixStream;
use sw8_protocol::frame::{self, Frame, Kind};

pub struct Wire {
    stream: UnixStream,
    /// The terminal as a client sees it: `Snapshot` and `Resync` start again, `Bytes` add.
    pub screen: Vec<u8>,
    /// How many `Resync` frames came.
    pub resyncs: u32,
}

impl Wire {
    /// Waits until the socket accepts.
    pub fn connect(socket: &Path) -> Wire {
        let stream = wait_for("the socket accepts", || UnixStream::connect(socket).ok());
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        Wire { stream, screen: Vec::new(), resyncs: 0 }
    }

    pub fn send(&mut self, message: &impl Serialize) {
        frame::write(&mut self.stream, &Frame::json(message)).expect("send a message");
    }

    pub fn input(&mut self, bytes: &str) {
        let frame = Frame { kind: Kind::Bytes, payload: bytes.into() };
        frame::write(&mut self.stream, &frame).expect("send input");
    }

    /// The next frame, or `None` when the other side closed.
    pub fn frame(&mut self) -> Option<Frame> {
        let frame = match frame::read(&mut self.stream) {
            Ok(frame) => frame?,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return None,
            Err(e) => panic!("no frame: {e}. Screen: {}", self.tail()),
        };
        match frame.kind {
            Kind::Json => {}
            Kind::Bytes => self.screen.extend(&frame.payload),
            Kind::Snapshot => self.screen = frame.payload.clone(),
            Kind::Resync => {
                self.resyncs += 1;
                self.screen = frame.payload.clone();
            }
        }
        Some(frame)
    }

    /// The next JSON message. Terminal data before it goes to `screen`.
    pub fn message<T: DeserializeOwned>(&mut self) -> T {
        self.until("a JSON message", |_, f| (f.kind == Kind::Json).then(|| f.parse().expect("parse")))
    }

    /// Reads frames until `check` gives a value.
    pub fn until<T>(&mut self, what: &str, mut check: impl FnMut(&Wire, &Frame) -> Option<T>) -> T {
        let end = Instant::now() + DEADLINE;
        while Instant::now() < end {
            let Some(frame) = self.frame() else { panic!("closed before {what}. Screen: {}", self.tail()) };
            if let Some(v) = check(self, &frame) {
                return v;
            }
        }
        panic!("timeout: {what}. Screen: {}", self.tail())
    }

    /// Reads until the screen contains `text`. Searches only what is new, because a screen can be large.
    pub fn see(&mut self, text: &str) {
        let find = |screen: &[u8]| screen.windows(text.len()).any(|s| s == text.as_bytes());
        if find(&self.screen) {
            return;
        }
        self.until(text, |w, f| {
            let new = match f.kind {
                Kind::Json => return None,
                Kind::Bytes => f.payload.len() + text.len(),
                Kind::Snapshot | Kind::Resync => w.screen.len(),
            };
            find(&w.screen[w.screen.len().saturating_sub(new)..]).then_some(())
        });
    }

    /// Reads until the other side closes.
    pub fn closed(&mut self) {
        let end = Instant::now() + DEADLINE;
        while self.frame().is_some() {
            assert!(Instant::now() < end, "timeout: the other side closes the connection");
        }
    }

    fn tail(&self) -> String {
        String::from_utf8_lossy(&self.screen[self.screen.len().saturating_sub(1000)..]).into_owned()
    }
}
