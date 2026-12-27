//! The page of an addon for its computer, for example for a sign-in. The program of the addon says what
//! to show, and the window draws it. It belongs to no project.

use crate::{
    Event, Proxy,
    computer::ComputerId,
    daemon::{self, Connect, Reader},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use sw8_protocol::client::{AddonSetup, Error, ErrorCode, Reply, Request, SetupAnswer};
use uuid::Uuid;

const PAUSE: Duration = Duration::from_millis(500);
/// The program of the addon says after a pick what holds now.
const PICK: Duration = Duration::from_secs(3);

pub struct Sheet {
    /// Tells it from an earlier one, whose late answers are dropped.
    pub id: u64,
    pub computer: ComputerId,
    /// What the daemon said last.
    known: Option<AddonSetup>,
    /// A text or a click of the user is on its way.
    sending: bool,
    /// By list: `None` while its pick is on its way, else why it did not work.
    picks: HashMap<String, Option<String>>,
    away: bool,
    /// Why nothing more comes.
    over: Option<String>,
    /// Why the last answer did not work.
    problem: Option<String>,
    connect: Connect,
    proxy: Proxy,
    /// Its drop ends the reads. `true`: the next one counts also without a change, because the reply to an answer
    /// can have an older state and arrive after a newer read.
    again: Arc<AtomicBool>,
}

pub enum News {
    Setup(Box<AddonSetup>),
    Away,
    Over(String),
    /// Of an answer of the user. It went out once, and nobody sends it again.
    Sent {
        list: Option<String>,
        result: Result<Box<AddonSetup>, String>,
    },
}

impl Sheet {
    /// `closing`: the one before. The daemon would give its page again, and that close would end it.
    pub fn open(
        id: u64,
        computer: ComputerId,
        addon: String,
        closing: Option<JoinHandle<()>>,
        connect: Connect,
        proxy: Proxy,
    ) -> Sheet {
        let again = Arc::new(AtomicBool::new(false));
        let request = Request::AddonSetupOpen { addon, local: computer.is_none() };
        let (there, events, here) = (connect.clone(), proxy.clone(), Arc::downgrade(&again));
        thread::spawn(move || {
            if let Some(closing) = closing {
                let _ = closing.join();
            }
            follow(id, &here, &request, &there, &events);
        });
        Sheet {
            id,
            computer,
            known: None,
            sending: false,
            picks: HashMap::new(),
            away: false,
            over: None,
            problem: None,
            connect,
            proxy,
            again,
        }
    }

    pub fn apply(&mut self, news: News) {
        match news {
            News::Setup(setup) => {
                self.away = false;
                self.over = setup.ended.clone();
                self.known = Some(*setup);
            }
            News::Away => self.away = true,
            News::Over(text) => self.over = Some(text),
            News::Sent { list, result } => {
                let problem = match result {
                    Ok(setup) => {
                        self.known = Some(*setup);
                        None
                    }
                    Err(text) => Some(text),
                };
                match (list, problem) {
                    (Some(list), None) => drop(self.picks.remove(&list)),
                    (Some(list), problem) => drop(self.picks.insert(list, problem)),
                    (None, problem) => (self.sending, self.problem) = (false, problem),
                }
            }
        }
    }

    pub fn is_over(&self) -> bool {
        self.over.is_some()
    }

    /// One click, one pick or one text. The text can be a login code, so nothing here keeps it.
    pub fn send(&mut self, answer: SetupAnswer) {
        let list = match &answer {
            SetupAnswer::Choice { choice, .. } => Some(choice.clone()),
            _ => None,
        };
        let ready = match &list {
            // The lists do not wait for each other.
            Some(list) => matches!(self.state(), "open" | "sending") && self.picks.get(list) != Some(&None),
            None => self.state() == "open",
        };
        let Some(session) = self.known.as_ref().map(|k| k.session).filter(|_| ready) else { return };
        match &list {
            Some(list) => drop(self.picks.insert(list.clone(), None)),
            None => (self.sending, self.problem) = (true, None),
        }
        let (id, connect, proxy, again) =
            (self.id, self.connect.clone(), self.proxy.clone(), self.again.clone());
        // The daemon answers a pick before the program does, and the old value would flash up.
        let value = {
            let list = list.clone();
            move |setup: &AddonSetup| {
                let lists = setup.state.iter().flat_map(|s| &s.choices);
                lists.filter(|c| Some(&c.id) == list.as_ref()).map(|c| c.value.clone()).next()
            }
        };
        let old = self.known.as_ref().and_then(&value);
        thread::spawn(move || {
            let mut result = ask_once(&connect, &Request::AddonSetupSend { session, answer });
            let (mut reader, until) = (Reader::new(connect), Instant::now() + PICK);
            while old.is_some()
                && result.as_ref().is_ok_and(|now| value(now) == old)
                && Instant::now() < until
            {
                thread::sleep(Duration::from_millis(100));
                let now = reader.try_ask(&Request::AddonSetupRead { session });
                result = now.and_then(|now| setup(now).map_err(|e| e.message));
            }
            let _ = proxy.send_event(Event::Sheet { id, news: News::Sent { list, result } });
            again.store(true, Ordering::Relaxed);
        });
    }

    /// The address that the user can open now.
    pub fn link(&self) -> Option<&str> {
        let state = self.known.as_ref()?.state.as_ref()?;
        state.link.as_ref().map(|l| l.url.as_str()).filter(|url| !self.is_over() && is_plain(url))
    }

    /// Ends it, also for another window. `then` runs after that.
    pub fn close(self, then: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
        let session = self.known.as_ref().map(|k| k.session).filter(|_| !self.is_over());
        let Some(session) = session else {
            then();
            return None;
        };
        let connect = self.connect.clone();
        Some(thread::spawn(move || {
            let _ = daemon::change(&connect, &Request::AddonSetupClose { session });
            then();
        }))
    }

    fn state(&self) -> &'static str {
        match () {
            () if self.over.is_some() => "over",
            () if self.away => "away",
            () if self.known.as_ref().is_none_or(|k| k.state.is_none()) => "starting",
            () if self.sending => "sending",
            () => "open",
        }
    }

    pub fn shown(&self, computer: Option<&str>) -> Value {
        let state = self.known.as_ref().and_then(|k| k.state.as_ref());
        json!({
            "id": self.id,
            "computer": computer,
            "title": self.known.as_ref().map(|k| &k.title),
            "state": self.state(),
            "text": state.map(|s| &s.text),
            "tone": state.map(|s| s.tone),
            "link": state.and_then(|s| s.link.as_ref()).filter(|_| self.link().is_some()),
            "input": state.and_then(|s| s.input.as_ref()),
            "choices": state.map(|s| s.choices.iter().map(|list| {
                let pick = self.picks.get(&list.id);
                json!({ "list": list, "sending": pick == Some(&None), "problem": pick })
            }).collect::<Vec<_>>()),
            "buttons": state.map(|s| &s.buttons),
            "problem": self.over.as_ref().or(self.problem.as_ref()),
        })
    }
}

/// The browser gets it as one argument, also from another computer.
fn is_plain(url: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c);
    url.len() > "https://".len() && url.starts_with("https://") && url.chars().all(plain)
}

fn ask_once(connect: &Connect, request: &Request) -> Result<Box<AddonSetup>, String> {
    setup(daemon::try_change(connect, request)?).map_err(|e| e.message)
}

fn setup(reply: Result<Reply, Error>) -> Result<Box<AddonSetup>, Error> {
    match reply? {
        Reply::AddonSetup(setup) => Ok(setup.into()),
        _ => Err(Error::new(ErrorCode::Internal, crate::UNEXPECTED)),
    }
}

/// One connection for all reads: behind SSH each new one starts a process there.
fn follow(id: u64, alive: &Weak<AtomicBool>, open: &Request, connect: &Connect, proxy: &Proxy) {
    let tell = |news| proxy.send_event(Event::Sheet { id, news }).is_ok();
    let first = match ask_once(connect, open) {
        Ok(setup) => setup,
        Err(text) => {
            tell(News::Over(text));
            return;
        }
    };
    let session: Uuid = first.session;
    if alive.strong_count() == 0 {
        // The user closed it before the daemon answered.
        return drop(daemon::change(connect, &Request::AddonSetupClose { session }));
    }
    let mut last = Some(first.clone());
    if !tell(News::Setup(first)) {
        return;
    }
    let mut reader = Reader::new(connect.clone());
    while last.as_ref().is_none_or(|l| l.ended.is_none()) {
        thread::sleep(PAUSE);
        // Before the read, so that it is newer than the reply.
        let Some(again) = alive.upgrade().map(|a| a.swap(false, Ordering::Relaxed)) else { return };
        let now = match reader.try_ask(&Request::AddonSetupRead { session }).map(setup) {
            Ok(Ok(now)) => Some(now),
            Ok(Err(e)) if e.code == ErrorCode::NotFound => {
                tell(News::Over("This page was closed.".into()));
                return;
            }
            Ok(Err(e)) => {
                tell(News::Over(e.message));
                return;
            }
            Err(_) => None,
        };
        // The same state again would only cost a redraw.
        if again || now != last {
            last.clone_from(&now);
            if !tell(now.map_or(News::Away, News::Setup)) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_plain;

    #[test]
    fn only_a_plain_https_address_reaches_the_browser() {
        assert!(is_plain("https://a.example/x?b=c&d=%20#e"));
        for bad in [
            "",
            "https://",
            "http://a.example",
            "file:///etc",
            "-a https://b",
            "https://a b",
            "https://a\u{202e}",
        ] {
            assert!(!is_plain(bad), "{bad}");
        }
    }
}
