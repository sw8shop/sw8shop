//! What the chats tell about the accounts of this computer, see `Request::Usage`.

use crate::{Daemon, action::LONGEST_RUN};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_contract::agent::{UsageAnswer, UsageAsk};
use sw8_protocol::{
    Home,
    client::{AccountUsage, UsageWindow},
};

/// The windows of an account and when a chat told them.
type Told = (Vec<UsageWindow>, u64);

type Accounts = BTreeMap<(String, Option<String>), Told>;

/// By addon and account. Kept in a file, so that a restart still shows it.
pub struct Usages {
    file: PathBuf,
    /// When each addon was asked without an agent.
    asked: Mutex<BTreeMap<String, u64>>,
    told: Mutex<Accounts>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Usages {
    /// A file that cannot be read is as good as none: the next chat tells the values again.
    pub fn load(home: &Home) -> Usages {
        let file = home.0.join("usage.json");
        let kept: Vec<_> =
            fs::read(&file).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
        Usages { file, asked: Mutex::default(), told: Mutex::new(kept.into_iter().collect()) }
    }

    pub fn tell(&self, provider: &str, account: Option<String>, windows: Vec<UsageWindow>) {
        let mut told = self.told.lock().unwrap();
        // An account that now has a name was the nameless one, told before the CLI could say it.
        if account.is_some() {
            told.remove(&(provider.into(), None));
        }
        told.insert((provider.into(), account), (windows, now()));
        let text = serde_json::to_vec(&told.iter().collect::<Vec<_>>()).unwrap_or_default();
        if let Err(e) = fs::write(&self.file, text) {
            eprintln!("{}: {e}", self.file.display());
        }
    }
}

/// An answer this old is asked for again, when somebody looks.
const OLD: u64 = 5 * 60;

impl Daemon {
    /// Asks each addon that can tell its usage without an agent, if nobody told it lately.
    async fn ask_usages(&self) {
        let due: Vec<_> = {
            let told = self.usage.told.lock().unwrap();
            let mut asked = self.usage.asked.lock().unwrap();
            let catalog = self.catalog.lock().unwrap();
            let fresh = |id: &str| {
                told.iter().any(|((provider, _), (_, at))| provider == id && now() < at + OLD)
                    || asked.get(id).is_some_and(|at| now() < at + OLD)
            };
            let due: Vec<_> = catalog
                .packages()
                .into_iter()
                .filter(|p| p.agents && !fresh(&p.id))
                .filter_map(|p| catalog.release(&p.id).ok())
                .filter(|release| release.manifest.agent.as_ref().is_some_and(|a| a.usage))
                .collect();
            asked.extend(due.iter().map(|release| (release.manifest.id.clone(), now())));
            due
        };
        for release in due {
            let ask = UsageAsk { contract: 1 };
            let answer = self.ask_alone(&release, &["usage"], &ask, LONGEST_RUN).await;
            // One that cannot tell stays as it was.
            if let Ok(Ok(usage)) = answer.map(serde_json::from_value::<UsageAnswer>) {
                self.usage.tell(&release.manifest.id, usage.account, usage.windows);
            }
        }
    }

    pub async fn account_usage(&self) -> Vec<AccountUsage> {
        self.ask_usages().await;
        let told = self.usage.told.lock().unwrap();
        let mut all = vec![];
        for package in self.catalog.lock().unwrap().packages().into_iter().filter(|p| p.agents) {
            let usage = |account: &Option<String>, windows, at| AccountUsage {
                provider: package.id.clone(),
                name: package.name.clone(),
                account: account.clone(),
                windows,
                at,
            };
            let before = all.len();
            let here = told.iter().filter(|((provider, _), _)| *provider == package.id);
            all.extend(here.map(|((_, account), (windows, at))| {
                let mut windows = windows.clone();
                // After its reset the value no longer holds.
                for window in windows.iter_mut().filter(|w| w.resets.is_some_and(|at| at <= now())) {
                    (window.used, window.resets) = (None, None);
                }
                usage(account, windows, Some(*at))
            }));
            if all.len() == before {
                all.push(usage(&None, vec![], None));
            }
        }
        all
    }
}
