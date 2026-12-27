//! What the user must learn also while they look elsewhere: an agent asks something or stopped at a limit,
//! or somebody sent a notice with `sw8shop notify`. The windows and the phone read and show them. A notice
//! waits here until one of them has it, also over a restart of the daemon.

use crate::{Daemon, Result, agent::Guard, at, caller::Caller, internal};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, Home,
    client::{Error, ErrorCode, Notice, NoticeFrom, NoticeKind, Reply},
};
use tokio::{
    sync::watch,
    time::{Instant, timeout},
};

/// A script that runs wild must not fill the disk with pictures. The sender learns it, so none gets lost.
const MOST_WAITING: usize = 200;
/// Those that a client has stay for the others that are open, and for one that lost its connection.
const MOST_TAKEN: usize = 20;
/// All of them go in one frame of 16 MiB.
const LONGEST_TEXT: usize = 16 << 10;
/// The most that macOS takes for a picture.
const LARGEST_IMAGE: u64 = 10 << 20;
const LONGEST_READ: Duration = Duration::from_secs(20);
/// An open window says long before that it has a notice.
const TAKEN_WAIT: Duration = Duration::from_secs(2);
/// A question that something else answers at once, such as a reviewer of the CLI, is none for the user. Its
/// text can also come a moment after the status.
const ASKS_FOR: Duration = Duration::from_secs(1);
/// With this file in the home, the window of this computer shows no notices.
const OFF: &str = "notifications-off";
/// With this file in the home, the user knows of the logins that earlier versions gave.
const TOLD_LOGINS: &str = "told-logins";

#[derive(Default)]
pub struct Notices {
    /// Oldest first.
    kept: Mutex<Vec<Kept>>,
    /// The id of the newest one.
    mark: watch::Sender<u64>,
    /// Up to where a client has them.
    taken: watch::Sender<u64>,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    notice: Notice,
    #[serde(skip)]
    taken: bool,
}

/// How the name of its copy ends, and its bytes.
type Picture = (&'static str, Vec<u8>);

impl Notices {
    /// Those of the last daemon that nobody has. Its questions are over: an agent that starts asks again.
    pub fn load(home: &Home) -> Notices {
        let kept = match fs::read(home.notices().join("waiting.json")) {
            Ok(text) => serde_json::from_slice::<Vec<Kept>>(&text).unwrap_or_else(|e| {
                eprintln!("the waiting notices cannot be read: {e}");
                vec![]
            }),
            Err(_) => vec![],
        };
        let images: Vec<_> = kept.iter().filter_map(|kept| kept.notice.image.clone()).collect();
        for file in fs::read_dir(home.notices()).into_iter().flatten().flatten().map(|file| file.path()) {
            if file.file_name().is_none_or(|name| name != "waiting.json") && !images.contains(&file) {
                let _ = fs::remove_file(file);
            }
        }
        let mark = kept.last().map_or(0, |kept| kept.notice.id);
        Notices { kept: Mutex::new(kept), mark: watch::Sender::new(mark), taken: watch::Sender::new(0) }
    }
}

/// What `watch_events` has seen of one run of an agent.
#[derive(Default)]
pub struct Seen {
    asks: Option<Instant>,
    told: bool,
    works: bool,
    limits: usize,
}

impl Seen {
    /// Tells the user once for each time that the agent begins to wait, and for each limit. What is over
    /// waits for nobody any more.
    pub fn look(&mut self, daemon: &Daemon, guard: &Guard) {
        match guard.asks() {
            None => self.end(daemon, guard.agent),
            Some(text) => {
                let since = *self.asks.get_or_insert_with(Instant::now);
                if !self.told && since.elapsed() >= ASKS_FOR {
                    self.told = true;
                    daemon.tell(NoticeKind::Asks, guard.agent, text);
                }
            }
        }
        let works = guard.works();
        if works && !self.works {
            daemon.over(NoticeKind::Limit, guard.agent);
            daemon.at_limit(guard.agent, None);
        }
        self.works = works;
        for (text, resets) in guard.limits(self.limits) {
            self.limits += 1;
            daemon.at_limit(
                guard.agent,
                Some(sw8_protocol::client::AtLimit {
                    // One that is over already would be due at once, again and again.
                    resets: resets.filter(|at| *at > crate::resume::now()),
                    goes_on: false,
                }),
            );
            daemon.tell(NoticeKind::Limit, guard.agent, text);
        }
    }

    /// It asks nothing now.
    pub fn end(&mut self, daemon: &Daemon, agent: AgentId) {
        self.asks = None;
        if std::mem::take(&mut self.told) {
            daemon.over(NoticeKind::Asks, agent);
        }
    }
}

impl Daemon {
    /// See `Agent::limit`.
    fn at_limit(&self, agent: AgentId, limit: Option<sw8_protocol::client::AtLimit>) {
        let kept = self.db.lock().unwrap().change_agent(agent, |settings| {
            (settings.limit, settings.continued) = (limit, false);
        });
        if let Err(e) = kept {
            eprintln!("agent {agent}: {}", e.message);
        }
    }

    pub fn notifications(&self) -> bool {
        !self.home.0.join(OFF).exists()
    }

    pub fn set_notifications(&self, on: bool) -> Result<()> {
        self.turn(OFF, on)
    }

    /// Something is off on this computer while the file `off` is in the home.
    pub fn turn(&self, off: &str, on: bool) -> Result<()> {
        let file = self.home.0.join(off);
        let done = match on {
            true => fs::remove_file(&file).or_else(|e| match e.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            }),
            false => fs::write(&file, ""),
        };
        done.map_err(|e| at(&file, e))
    }

    /// See `Request::Notify`.
    pub async fn notify(&self, text: String, image: Option<Picture>, caller: &Caller) -> Result<Reply> {
        let invalid = |message: String| Error::new(ErrorCode::InvalidRequest, message);
        if text.trim().is_empty() {
            return Err(invalid("the text is empty".into()));
        }
        if text.len() > LONGEST_TEXT {
            return Err(invalid(format!("the text has more than {LONGEST_TEXT} bytes")));
        }
        let from = match caller {
            Caller::User => None,
            Caller::Agent { id, .. } => Some(self.notice_from(*id)?),
        };
        let mut taken = self.notices.taken.subscribe();
        let id = self.add_notice(NoticeKind::Message, from, text, image)?;
        let received = timeout(TAKEN_WAIT, taken.wait_for(|taken| *taken >= id)).await.is_ok();
        Ok(Reply::Notified { received })
    }

    /// Once: the full logins that earlier versions gave to other computers are still there. A connection can need
    /// them, so only the user takes them away.
    pub fn tell_of_old_logins(&self) {
        let told = self.home.0.join(TOLD_LOGINS);
        if told.exists() {
            return;
        }
        let tell = || {
            let Reply::Logins { logins, .. } = self.logins()? else { return Ok(()) };
            for login in logins.iter().filter(|login| login.full) {
                let name = if login.name.is_empty() { "A computer" } else { &login.name };
                let text = format!("{name} can still log in to this computer with full ssh access.");
                self.add_notice(NoticeKind::Login, None, text, None)?;
            }
            fs::write(&told, "").map_err(|e| at(&told, e))
        };
        if let Err(e) = tell() {
            eprintln!("no notice of the old logins: {}", e.message);
        }
    }

    fn tell(&self, kind: NoticeKind, agent: AgentId, text: String) {
        let told = self.notice_from(agent).and_then(|from| self.add_notice(kind, Some(from), text, None));
        if let Err(e) = told {
            eprintln!("agent {agent}: no notice: {}", e.message);
        }
    }

    /// Those of sw8shop itself about something that is over leave the queue.
    fn over(&self, kind: NoticeKind, agent: AgentId) {
        let mut kept = self.notices.kept.lock().unwrap();
        let before = kept.len();
        kept.retain(|Kept { notice, taken }| {
            *taken || notice.kind != kind || notice.from.as_ref().is_none_or(|from| from.agent != agent)
        });
        if kept.len() != before {
            self.store_notices(&kept);
        }
    }

    fn notice_from(&self, agent: AgentId) -> Result<NoticeFrom> {
        let agent = self.agent(agent)?.agent;
        let project_name = self.project(agent.project)?.name;
        Ok(NoticeFrom { agent: agent.id, name: agent.name, project: agent.project, project_name })
    }

    fn add_notice(
        &self,
        kind: NoticeKind,
        from: Option<NoticeFrom>,
        text: String,
        image: Option<Picture>,
    ) -> Result<u64> {
        let folder = self.home.notices();
        fs::DirBuilder::new().recursive(true).private().create(&folder).map_err(|e| at(&folder, e))?;
        let mut kept = self.notices.kept.lock().unwrap();
        if kept.iter().filter(|kept| !kept.taken).count() >= MOST_WAITING {
            let message = format!("{MOST_WAITING} notifications wait already until the user opens sw8shop");
            return Err(Error::new(ErrorCode::NotReady, message));
        }
        // The time, so that it also grows over a restart.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let id = (now.as_millis() as u64).max(*self.notices.mark.borrow() + 1);
        let image = match image {
            None => None,
            Some((end, bytes)) => {
                let file = folder.join(format!("{id}.{end}"));
                fs::write(&file, bytes).map_err(|e| at(&file, e))?;
                Some(file)
            }
        };
        let notice = Notice { id, at: now.as_secs(), kind, from, text, image };
        kept.push(Kept { notice, taken: false });
        self.store_notices(&kept);
        self.notices.mark.send_replace(id);
        Ok(id)
    }

    /// If this fails they only do not last over a restart.
    fn store_notices(&self, kept: &[Kept]) {
        let last = |kept: &&Kept| !kept.taken && kept.notice.kind != NoticeKind::Asks;
        let waiting: Vec<&Kept> = kept.iter().filter(last).collect();
        let file = self.home.notices().join("waiting.json");
        let new = file.with_extension("new");
        let text = serde_json::to_vec(&waiting).unwrap_or_default();
        if let Err(e) = fs::write(&new, text).and_then(|()| fs::rename(&new, &file)) {
            eprintln!("{}: {e}", file.display());
        }
    }

    /// See `Request::Notices`.
    pub async fn read_notices(&self, after: Option<u64>) -> Reply {
        let Some(after) = after else {
            let kept = self.notices.kept.lock().unwrap();
            let waiting = kept.iter().filter(|kept| !kept.taken).map(|kept| kept.notice.clone()).collect();
            return Reply::Notices { mark: *self.notices.mark.borrow(), notices: waiting };
        };
        self.take_notices(after);
        let mut mark = self.notices.mark.subscribe();
        let _ = timeout(LONGEST_READ, mark.wait_for(|now| *now > after)).await;
        let kept = self.notices.kept.lock().unwrap();
        let new = kept.iter().map(|kept| &kept.notice).filter(|notice| notice.id > after);
        // One that is over by now is not here, but its id is passed.
        Reply::Notices { mark: after.max(*self.notices.mark.borrow()), notices: new.cloned().collect() }
    }

    /// A client has them up to `mark`.
    fn take_notices(&self, mark: u64) {
        let mut kept = self.notices.kept.lock().unwrap();
        let mut news = false;
        for kept in kept.iter_mut().filter(|kept| !kept.taken && kept.notice.id <= mark) {
            (kept.taken, news) = (true, true);
        }
        if !news {
            return;
        }
        let mut old = kept.iter().filter(|kept| kept.taken).count().saturating_sub(MOST_TAKEN);
        kept.retain(|Kept { notice, taken }| {
            let goes = *taken && old > 0;
            if goes {
                old -= 1;
                notice.image.iter().for_each(|image| drop(fs::remove_file(image)));
            }
            !goes
        });
        self.store_notices(&kept);
        self.notices.taken.send_modify(|taken| *taken = mark.max(*taken));
    }

    pub async fn notice_image(&self, id: u64) -> Result<Reply> {
        let gone = || Error::new(ErrorCode::NotFound, "the notification has no picture, or it is too old");
        let file = {
            let kept = self.notices.kept.lock().unwrap();
            kept.iter().find(|kept| kept.notice.id == id).and_then(|kept| kept.notice.image.clone())
        };
        let file = file.ok_or_else(gone)?;
        let read = move || fs::read(&file).map_err(|e| at(&file, e));
        let bytes = tokio::task::spawn_blocking(read).await.map_err(internal)??;
        Ok(Reply::File { size: bytes.len() as u64, data: STANDARD.encode(bytes) })
    }
}

pub fn picture(path: &Path) -> Result<Picture> {
    let invalid = |m: &str| Error::new(ErrorCode::InvalidRequest, format!("{}: {m}", path.display()));
    let size = fs::metadata(path).map_err(|e| invalid(&e.to_string()))?.len();
    if size > LARGEST_IMAGE {
        return Err(invalid("a picture for a notification has at most 10 MB"));
    }
    let bytes = fs::read(path).map_err(|e| invalid(&e.to_string()))?;
    let end = match &bytes[..] {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xff, 0xd8, 0xff, ..] => "jpg",
        [b'G', b'I', b'F', b'8', ..] => "gif",
        _ => return Err(invalid("a picture for a notification is a PNG, JPEG or GIF")),
    };
    Ok((end, bytes))
}
