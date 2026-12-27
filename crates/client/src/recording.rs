//! The recording of this client for dictation, until the daemon of its agent has it. The page gives the
//! sound in pieces, so a page or a process that ends loses at most the last one.

use crate::ComputerId;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_protocol::Home;
use uuid::Uuid;

/// Of 16 kHz mono with 16 bits.
const BYTES_A_SECOND: usize = 32_000;
/// In seconds. As base64 it must fit into one frame of the daemon.
const LONGEST: usize = 360;

#[derive(Serialize, Deserialize)]
struct About {
    /// The daemon takes the same one only once.
    id: Uuid,
    computer: ComputerId,
    agent: Uuid,
    name: String,
    at: u64,
}

pub struct Recording {
    about: About,
    dir: PathBuf,
    bytes: usize,
    pub sending: bool,
    /// Why the daemon does not have it.
    pub problem: Option<String>,
}

fn folder(home: &Home) -> PathBuf {
    home.0.join("recording")
}

impl Recording {
    /// One that an earlier run of this client left.
    pub fn load(home: &Home) -> Option<Recording> {
        let dir = folder(home);
        let about = serde_json::from_slice(&fs::read(dir.join("about.json")).ok()?).ok()?;
        let bytes = fs::metadata(dir.join("sound")).map_or(0, |sound| sound.len() as usize);
        (bytes > 0).then_some(Recording { about, dir, bytes, sending: false, problem: None })
    }

    pub fn begin(home: &Home, computer: ComputerId, agent: Uuid, name: String) -> io::Result<Recording> {
        let dir = folder(home);
        fs::create_dir_all(&dir)?;
        private(&dir)?;
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let about = About { id: Uuid::new_v4(), computer, agent, name, at };
        fs::write(dir.join("sound"), "")?;
        fs::write(dir.join("about.json"), serde_json::to_vec(&about)?)?;
        Ok(Recording { about, dir, bytes: 0, sending: false, problem: None })
    }

    pub fn add(&mut self, piece: &str) -> io::Result<()> {
        let mut piece = STANDARD.decode(piece).map_err(io::Error::other)?;
        piece.truncate((LONGEST * BYTES_A_SECOND).saturating_sub(self.bytes));
        OpenOptions::new().append(true).open(self.dir.join("sound"))?.write_all(&piece)?;
        self.bytes += piece.len();
        Ok(())
    }

    /// Where it goes: the computer, the agent and its own id.
    pub fn aim(&self) -> (ComputerId, Uuid, Uuid) {
        (self.about.computer, self.about.agent, self.about.id)
    }

    /// The whole as a WAV file in base64.
    pub fn wav(&self) -> io::Result<String> {
        let sound = fs::read(self.dir.join("sound"))?;
        let size = sound.len() as u32;
        let mut wav = Vec::with_capacity(44 + sound.len());
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        // PCM, one channel.
        wav.extend([1, 0, 1, 0]);
        wav.extend(16_000u32.to_le_bytes());
        wav.extend((BYTES_A_SECOND as u32).to_le_bytes());
        // Bytes and bits of a sample.
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        wav.extend(sound);
        Ok(STANDARD.encode(wav))
    }

    pub fn remove(self) {
        let _ = fs::remove_dir_all(self.dir);
    }

    pub fn shown(&self) -> Value {
        json!({
            "computer": self.about.computer,
            "agent": self.about.agent,
            "name": self.about.name,
            "at": self.about.at,
            "seconds": self.bytes / BYTES_A_SECOND,
            "sending": self.sending,
            "problem": self.problem,
        })
    }
}

/// Only this user can read it. On Windows the folder of the user is private already.
fn private(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}
