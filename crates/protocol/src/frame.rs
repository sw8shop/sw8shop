//! `[kind u8][len u32 LE][payload]`. JSON for control, raw bytes for terminal data.

use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};

pub const HEADER: usize = 5;
/// A reader allocates the length that a header names, so a wrong or hostile one must not fill the memory.
pub const MAX_PAYLOAD: usize = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// One JSON control message.
    Json = 0,
    /// Terminal bytes: program output one way, keyboard input the other way.
    Bytes = 1,
    /// VT bytes that paint the whole terminal. The receiver resets first.
    /// `Bytes` frames that follow continue exactly from this state.
    Snapshot = 2,
    /// A `Snapshot` nobody asked for: output was dropped, so everyone repaints.
    Resync = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn json(msg: &impl Serialize) -> Frame {
        let payload = serde_json::to_vec(msg).expect("protocol types always serialize");
        Frame { kind: Kind::Json, payload }
    }
    pub fn parse<T: DeserializeOwned>(&self) -> io::Result<T> {
        if self.kind != Kind::Json {
            return Err(invalid(format!("expected a JSON frame, got {:?}", self.kind)));
        }
        serde_json::from_slice(&self.payload).map_err(|e| invalid(e.to_string()))
    }
    pub fn header(kind: Kind, len: usize) -> [u8; HEADER] {
        let l = (len as u32).to_le_bytes();
        [kind as u8, l[0], l[1], l[2], l[3]]
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + self.payload.len());
        out.extend(Frame::header(self.kind, self.payload.len()));
        out.extend(&self.payload);
        out
    }
}

/// Checks a header. Async readers call this, then read the returned length.
pub fn parse_header(h: [u8; HEADER]) -> io::Result<(Kind, usize)> {
    let kind = match h[0] {
        0 => Kind::Json,
        1 => Kind::Bytes,
        2 => Kind::Snapshot,
        3 => Kind::Resync,
        k => return Err(invalid(format!("unknown frame kind {k}"))),
    };
    let len = u32::from_le_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(invalid(format!("frame of {len} bytes is over the limit")));
    }
    Ok((kind, len))
}

/// Reads one frame. `None` means that the peer closed between frames.
pub fn read(r: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut h = [0; HEADER];
    loop {
        match r.read(&mut h[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    r.read_exact(&mut h[1..])?;
    let (kind, len) = parse_header(h)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload)?;
    Ok(Some(Frame { kind, payload }))
}

pub fn write(w: &mut impl Write, frame: &Frame) -> io::Result<()> {
    w.write_all(&frame.encode())
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_then_clean_eof_then_truncation() {
        let frames = [
            Frame { kind: Kind::Bytes, payload: vec![0x1b, 0, 255] },
            Frame { kind: Kind::Snapshot, payload: vec![] },
            Frame::json(&crate::client::Request::TerminalList),
        ];
        let wire: Vec<u8> = frames.iter().flat_map(Frame::encode).collect();
        let mut r = &wire[..];
        for f in &frames {
            assert_eq!(read(&mut r).unwrap().as_ref(), Some(f));
        }
        assert_eq!(read(&mut r).unwrap(), None);
        assert!(read(&mut &wire[..2]).is_err());
    }

    #[test]
    fn hostile_headers_are_refused() {
        assert!(parse_header([9, 0, 0, 0, 0]).is_err());
        assert!(parse_header([1, 255, 255, 255, 255]).is_err());
    }
}
