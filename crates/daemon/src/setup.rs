//! The page that an installed addon has for this computer, for example for a login. One program of the
//! addon lives as long as the page. It says what to show and gets what the user does. Both can be
//! secret, so they are only in memory and never in a log or an error.

use crate::{Daemon, Result, action::Group, create::Scratch, internal, package::Release};
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use sw8_contract::setup::Hello;
use sw8_protocol::client::{AddonSetup, Error, ErrorCode, SetupAnswer, SetupState};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Notify, mpsc},
    time::{Instant, sleep_until},
};
use uuid::Uuid;

/// A window that is gone does not read. After this time without a read the page closes.
const UNREAD: Duration = Duration::from_secs(120);
/// Of one state: a program that writes without a newline must not fill the memory.
const LONGEST_LINE: u64 = 64 << 10;
/// Answers that the program has not read yet, so that they cannot fill the memory.
const MOST_WAITING: usize = 8;

pub struct Page {
    session: Uuid,
    release: Arc<Release>,
    shown: Mutex<Shown>,
    answers: mpsc::Sender<Vec<u8>>,
    close: Notify,
}

struct Shown {
    state: Option<SetupState>,
    ended: Option<String>,
    read: Instant,
}

impl Page {
    pub fn info(&self) -> AddonSetup {
        let mut shown = self.shown.lock().unwrap();
        shown.read = Instant::now();
        let manifest = &self.release.manifest;
        AddonSetup {
            session: self.session,
            addon: manifest.id.clone(),
            title: manifest.setup.as_ref().map(|setup| setup.title.clone()).unwrap_or_default(),
            release: self.release.digest.clone(),
            state: shown.state.clone(),
            ended: shown.ended.clone(),
        }
    }

    /// Only what the state offers.
    pub fn send(&self, answer: SetupAnswer) -> Result<()> {
        let shown = self.shown.lock().unwrap();
        if let Some(why) = &shown.ended {
            return Err(Error::new(ErrorCode::Conflict, format!("the page has ended: {why}")));
        }
        let offered = shown.state.as_ref().is_some_and(|state| match &answer {
            SetupAnswer::Button { button } => state.buttons.iter().any(|b| b.id == *button),
            SetupAnswer::Input { input, .. } => state.input.as_ref().is_some_and(|i| i.id == *input),
            SetupAnswer::Choice { choice, option } => {
                state.choices.iter().any(|c| c.id == *choice && c.options.iter().any(|o| o.id == *option))
            }
        });
        if !offered {
            return Err(Error::new(ErrorCode::Conflict, "the page shows something else now, look again"));
        }
        let mut line = serde_json::to_vec(&answer).map_err(internal)?;
        line.push(b'\n');
        self.answers
            .try_send(line)
            .map_err(|_| Error::new(ErrorCode::NotReady, "the addon does not take it now, try again"))
    }

    pub fn close_if_of(&self, addon: &str) -> bool {
        let its = self.release.manifest.id == addon;
        if its {
            self.close.notify_one();
        }
        its
    }

    fn open(&self) -> bool {
        self.shown.lock().unwrap().ended.is_none()
    }

    /// Shows what the program says until it ends, is closed or nobody looks any more.
    async fn run(&self, child: &mut Child, mut answers: mpsc::Receiver<Vec<u8>>) -> String {
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return "the addon has no pipes".into();
        };
        let write = async {
            while let Some(line) = answers.recv().await {
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
            std::future::pending::<()>().await
        };
        let read = async {
            let mut lines = BufReader::new(stdout);
            loop {
                let mut line = vec![];
                match (&mut lines).take(LONGEST_LINE).read_until(b'\n', &mut line).await {
                    Ok(_) if line.ends_with(b"\n") => {}
                    Ok(n) if n as u64 == LONGEST_LINE => return "the addon said too much at once".into(),
                    _ => return "the addon has finished".into(),
                }
                // Without the text: it can have a secret.
                let Ok(state) = serde_json::from_slice::<SetupState>(&line) else {
                    return "the addon gave a wrong state".into();
                };
                if state.link.as_ref().is_some_and(|link| !link.url.starts_with("https://")) {
                    return "the addon gave an address that is not https".into();
                }
                self.shown.lock().unwrap().state = Some(state);
            }
        };
        let unread = async {
            loop {
                let end = self.shown.lock().unwrap().read + UNREAD;
                if end <= Instant::now() {
                    break;
                }
                sleep_until(end).await;
            }
        };
        tokio::select! {
            why = read => why,
            () = write => unreachable!("it never ends"),
            () = unread => "nobody looked at it any more".into(),
            () = self.close.notified() => "it was closed".into(),
        }
    }
}

impl Daemon {
    /// The program of the latest release that the user installed here.
    pub fn open_setup(self: &Arc<Self>, addon: &str, local: bool) -> Result<AddonSetup> {
        let mut pages = self.setups.lock().unwrap();
        if let Some(page) = pages.iter().find(|p| p.release.manifest.id == addon && p.open()) {
            return Ok(page.info());
        }
        let release = self.catalog.lock().unwrap().release(addon);
        let release = release.map_err(|e| Error::new(ErrorCode::NotFound, e))?;
        let Some(setup) = &release.manifest.setup else {
            let message = format!("the addon {addon:?} has no page for this computer");
            return Err(Error::new(ErrorCode::NotFound, message));
        };
        let session = Uuid::new_v4();
        let folder = Scratch::new(self.home.setups().join(session.to_string()))?;
        let mut command = Command::from(self.addon_command(&release, &setup.command, &folder.0)?);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
        let group = Group::of(&child)?;

        let (sender, answers) = mpsc::channel(MOST_WAITING);
        let hello = serde_json::to_string(&Hello { contract: 1, local }).map_err(internal)?;
        sender.try_send(format!("{hello}\n").into_bytes()).map_err(internal)?;
        let page = Arc::new(Page {
            session,
            release: release.clone(),
            shown: Mutex::new(Shown { state: None, ended: None, read: Instant::now() }),
            answers: sender,
            close: Notify::new(),
        });
        // The ended one of the last time.
        pages.retain(|p| p.release.manifest.id != addon);
        pages.push(page.clone());
        let opened = page.info();
        let daemon = self.clone();
        tokio::spawn(async move {
            let why = page.run(&mut child, answers).await;
            // First the group, because the pid is free after the wait.
            drop(group);
            let _ = child.wait().await;
            drop(folder);
            daemon.messages.forget_checks(&page.release.manifest.id);
            page.shown.lock().unwrap().ended = Some(why);
        });
        Ok(opened)
    }

    pub fn setup(&self, session: Uuid) -> Result<Arc<Page>> {
        let pages = self.setups.lock().unwrap();
        let page = pages.iter().find(|page| page.session == session).cloned();
        page.ok_or_else(|| Error::new(ErrorCode::NotFound, "the page is closed"))
    }

    pub fn close_setup(&self, session: Uuid) {
        self.setups.lock().unwrap().retain(|page| {
            if page.session == session {
                page.close.notify_one();
            }
            page.session != session
        });
    }
}
