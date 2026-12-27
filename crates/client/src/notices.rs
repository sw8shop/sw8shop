//! What agents and people tell the user, from every connected computer. Each notice is one of the system.
//! Those that waited while no client was open, and those that come in a burst, are a list in the page.

use crate::{Event, Proxy, Reader, computer::ComputerId, daemon};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use sw8_protocol::client::{Notice, Reply, Request};
use uuid::Uuid;

/// More at once than this are one notice of the system and a list.
pub const BURST: usize = 3;
/// After a read without an answer, as while the computer is away.
const AGAIN: Duration = Duration::from_secs(5);

/// One notice for the system of this device.
pub struct SystemNotice {
    pub id: u64,
    pub title: String,
    pub text: String,
    /// A copy that the system may move or keep. The next start of the client removes what is left.
    pub image: Option<PathBuf>,
}

pub struct Item {
    pub id: u64,
    pub computer: ComputerId,
    pub notice: Notice,
    /// The copy on this device.
    pub image: Option<PathBuf>,
    pub opened: bool,
}

#[derive(Default)]
pub struct Notices {
    pub last: u64,
    /// The system was asked in this run.
    pub asked: bool,
    /// The system shows them. `None`: it has not answered yet.
    pub allowed: Option<bool>,
    /// By the epoch of the computer.
    readers: BTreeMap<u64, Reader>,
    pub list: Vec<Item>,
    /// Some of the list came while the client ran.
    pub away: bool,
    /// Where a click on a notice of the system leads. `None`: to the list.
    pub shown: BTreeMap<u64, Option<(ComputerId, Notice)>>,
}

pub fn folder(home: &Path) -> PathBuf {
    home.join("notices")
}

impl Notices {
    /// Reads exactly from these computers. One that is not read keeps its notices for another client.
    pub fn read(&mut self, from: Vec<(ComputerId, u64, daemon::Connect)>, dir: &Path, proxy: &Proxy) {
        self.readers.retain(|epoch, _| from.iter().any(|(_, e, _)| e == epoch));
        for (computer, epoch, connect) in from {
            self.readers.entry(epoch).or_insert_with(|| {
                let stop = Arc::new(AtomicBool::new(false));
                let (stopped, dir, proxy) = (stop.clone(), dir.to_owned(), proxy.clone());
                thread::spawn(move || {
                    let mut after = None;
                    while !stopped.load(Ordering::Relaxed) {
                        let Ok(Reply::Notices { mark, notices }) =
                            daemon::change(&connect, &Request::Notices { after })
                        else {
                            thread::sleep(AGAIN);
                            continue;
                        };
                        let notices: Vec<_> = notices
                            .into_iter()
                            .map(|notice| {
                                let image =
                                    notice.image.as_ref().and_then(|_| copy(&connect, notice.id, &dir));
                                (notice, image)
                            })
                            .collect();
                        // The next read tells the daemon that this client has them.
                        if stopped.load(Ordering::Relaxed) {
                            return;
                        }
                        let waited = after.is_none();
                        if !notices.is_empty()
                            && proxy.send_event(Event::Notices { computer, epoch, waited, notices }).is_err()
                        {
                            return;
                        }
                        after = Some(mark);
                    }
                });
                Reader(stop)
            });
        }
    }

    pub fn id(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    pub fn clear(&mut self) {
        for image in self.list.drain(..).filter_map(|item| item.image) {
            let _ = std::fs::remove_file(image);
        }
        self.away = false;
    }

    /// The picture of one of the list, for the page.
    pub fn picture(&self, id: u64) -> Value {
        let file = self.list.iter().find(|item| item.id == id).and_then(|item| item.image.as_ref());
        let url = file.and_then(|file| std::fs::read(file).ok()).and_then(|bytes| {
            let kind = kind(&bytes)?;
            let kind = if kind == "jpg" { "jpeg" } else { kind };
            Some(format!("data:image/{kind};base64,{}", STANDARD.encode(bytes)))
        });
        json!({ "id": id, "url": url })
    }
}

fn copy(connect: &daemon::Connect, id: u64, dir: &Path) -> Option<PathBuf> {
    let Ok(Reply::File { data, .. }) = daemon::change(connect, &Request::NoticeImage { id }) else {
        return None;
    };
    let bytes = STANDARD.decode(data).ok()?;
    std::fs::create_dir_all(dir).ok()?;
    // Another computer chooses neither the name nor the kind of a file here.
    let file = dir.join(format!("{}.{}", Uuid::new_v4(), kind(&bytes)?));
    std::fs::write(&file, bytes).ok()?;
    Some(file)
}

fn kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xff, 0xd8, 0xff, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        _ => None,
    }
}
