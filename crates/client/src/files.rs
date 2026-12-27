//! Files that the user adds to a message. For an agent on this computer one goes by its path. All others are
//! copied to the agent's computer, each on a connection of its own: from a file here, or in pieces
//! from the page, which alone has what the user pasted or chose on a phone.

use crate::{
    Client, Event, NOT_CONNECTED,
    computer::ComputerId,
    daemon::{self, Stop},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};
use sw8_protocol::{
    AgentId,
    client::Request,
    frame::{self, Frame, Kind},
};
use uuid::Uuid;

/// Small enough that the progress shows.
const PIECE: usize = 256 << 10;

/// Those that this client copies, or that failed and can start again.
#[derive(Default)]
pub(crate) struct Copies {
    all: HashMap<Uuid, Copy>,
    turns: HashMap<AgentId, Receiver<()>>,
}

impl Copies {
    /// The box lists files as they arrive, and a message can speak of the first and the second. So each one asks
    /// only after the daemon has answered the one before, whose sender is dropped then.
    fn turn(&mut self, agent: AgentId) -> (Option<Receiver<()>>, Sender<()>) {
        let (mine, next) = mpsc::channel();
        (self.turns.insert(agent, next), mine)
    }
}

struct Copy {
    stop: Stop,
    from: Option<(ComputerId, AgentId, PathBuf)>,
    pieces: Option<Sender<Vec<u8>>>,
}

enum Source {
    File(File),
    Page(Receiver<Vec<u8>>),
}

pub struct Copied {
    id: Uuid,
    /// Why nothing of it is in the message box. One that broke off is there, with its reason.
    refused: Option<String>,
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into()
}

impl Client {
    /// Files and folders of this computer.
    pub(crate) fn add_files(
        &mut self,
        computer: ComputerId,
        agent: AgentId,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<()> {
        for path in paths {
            let id = Uuid::new_v4();
            if computer.is_some() {
                self.copy_file(computer, agent, id, path)?;
                continue;
            }
            let name = name_of(&path);
            let Some(known) = self.computers.get(&computer).filter(|c| c.up()) else {
                self.tell_host("fileRefused", &json!({ "id": id, "text": NOT_CONNECTED }))?;
                continue;
            };
            let (connect, proxy) = (known.connect.clone(), self.proxy.clone());
            let (before, mine) = self.copies.turn(agent);
            thread::spawn(move || {
                let _ = before.map(|before| before.recv());
                let result = daemon::change(&connect, &Request::FileAdd { agent, id, path });
                drop(mine);
                let refused = result.err().map(|e| format!("{name}: {e}"));
                let _ = proxy.send_event(Event::FileCopied(Copied { id, refused }));
            });
        }
        Ok(())
    }

    fn copy_file(
        &mut self,
        computer: ComputerId,
        agent: AgentId,
        id: Uuid,
        path: PathBuf,
    ) -> anyhow::Result<()> {
        let name = name_of(&path);
        let whose = self.tab.as_ref().filter(|t| t.id == agent).map_or("the agent", |t| &t.name);
        let opened = File::open(&path).and_then(|file| Ok((file.metadata()?, file)));
        let refused = match &opened {
            Ok((about, _)) if about.is_dir() => {
                format!("Folders work only on the computer where {whose} runs.")
            }
            Ok(_) => String::new(),
            Err(e) => format!("{name}: {e}"),
        };
        let Some((about, file)) = opened.ok().filter(|_| refused.is_empty()) else {
            return self.tell_host("fileRefused", &json!({ "id": id, "text": refused }));
        };
        let added = json!({ "id": id, "agent": agent, "name": name, "size": about.len(), "again": true });
        self.tell_host("fileAdded", &added)?;
        self.copy(computer, agent, id, name, about.len(), Source::File(file))?;
        if let Some(copy) = self.copies.all.get_mut(&id) {
            copy.from = Some((computer, agent, path));
        }
        Ok(())
    }

    /// The page gives the pieces, each after `fileMore`.
    pub(crate) fn copy_from_page(
        &mut self,
        computer: ComputerId,
        agent: AgentId,
        id: Uuid,
        name: String,
        size: u64,
    ) -> anyhow::Result<()> {
        let (pieces, source) = mpsc::channel();
        self.copy(computer, agent, id, name, size, Source::Page(source))?;
        if let Some(copy) = self.copies.all.get_mut(&id) {
            copy.pieces = Some(pieces);
        }
        Ok(())
    }

    /// `None`: the page cannot read it any more.
    pub(crate) fn file_piece(&mut self, id: Uuid, data: Option<&str>) {
        let Some(copy) = self.copies.all.get_mut(&id) else { return };
        let piece = data.and_then(|data| STANDARD.decode(data).ok());
        match (piece, &copy.pieces) {
            (Some(piece), Some(pieces)) => drop(pieces.send(piece)),
            _ => copy.pieces = None,
        }
    }

    pub(crate) fn copy_again(&mut self, id: Uuid) -> anyhow::Result<()> {
        match self.copies.all.remove(&id).and_then(|copy| copy.from) {
            Some((computer, agent, path)) => self.copy_file(computer, agent, id, path),
            None => Ok(()),
        }
    }

    pub(crate) fn remove_file(
        &mut self,
        computer: ComputerId,
        agent: AgentId,
        id: Uuid,
    ) -> anyhow::Result<()> {
        if let Some(copy) = self.copies.all.remove(&id) {
            copy.stop.stop();
        }
        self.form(computer, "fileRemoved", Request::FileRemove { agent, id })
    }

    pub(crate) fn file_copied(&mut self, Copied { id, refused }: Copied) -> anyhow::Result<()> {
        match refused {
            Some(text) => self.tell_host("fileRefused", &json!({ "id": id, "text": text })),
            None => Ok(()),
        }
    }

    fn copy(
        &mut self,
        computer: ComputerId,
        agent: AgentId,
        id: Uuid,
        name: String,
        size: u64,
        source: Source,
    ) -> anyhow::Result<()> {
        let Some(known) = self.computers.get(&computer).filter(|c| c.up()) else {
            return self
                .tell_host("fileRefused", &json!({ "id": id, "text": format!("{name}: {NOT_CONNECTED}") }));
        };
        // With a login of its own, so a large one holds up nothing else.
        let connect =
            known.remote.as_ref().map_or_else(|| known.connect.clone(), |remote| remote.link.alone());
        let (stop, proxy) = (Stop::default(), self.proxy.clone());
        self.copies.all.insert(id, Copy { stop: stop.clone(), from: None, pieces: None });
        let (before, mine) = self.copies.turn(agent);
        thread::spawn(move || {
            let request = Request::FileCopy { agent, id, name: name.clone(), size };
            let opened = daemon::open_until(&connect, &stop);
            let _ = before.map(|before| before.recv());
            let opened = opened.and_then(|stream| daemon::stream(stream, &request));
            drop(mine);
            let refused = match opened {
                // The user removed it.
                Err(_) if stop.stopped() => None,
                Err(text) if text.contains(&name) => Some(text),
                Err(text) => Some(format!("{name}: {text}")),
                Ok(mut stream) => {
                    let mut left = size;
                    let mut send = |piece: Vec<u8>| {
                        left = left.saturating_sub(piece.len() as u64);
                        frame::write(&mut stream, &Frame { kind: Kind::Bytes, payload: piece }).is_ok()
                            && left > 0
                    };
                    match source {
                        // A file that grows meanwhile is cut at the size that it had.
                        Source::File(file) => {
                            let mut file = file.take(size);
                            loop {
                                let mut piece = Vec::with_capacity(PIECE);
                                let read = (&mut file).take(PIECE as u64).read_to_end(&mut piece);
                                if read.is_err() || piece.is_empty() || !send(piece) {
                                    break;
                                }
                            }
                        }
                        Source::Page(pieces) if size > 0 => loop {
                            let _ = proxy.send_event(Event::FileMore(id));
                            if !pieces.recv().is_ok_and(&mut send) {
                                break;
                            }
                        },
                        Source::Page(_) => {}
                    }
                    // The daemon has the end, or says in the box what is wrong with it.
                    if left == 0 {
                        let _ = frame::read(&mut stream);
                    }
                    None
                }
            };
            stop.stop();
            let _ = proxy.send_event(Event::FileCopied(Copied { id, refused }));
        });
        Ok(())
    }
}
