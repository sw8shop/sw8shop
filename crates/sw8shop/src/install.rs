//! The hidden `sw8shop install FOLDER`: the program in FOLDER, with every file beside it, replaces the
//! installed one. The public installers and the daemon's update run it after they checked the signed
//! files. It stops the daemon and starts the next one, so it runs apart from both.
//! `sw8shop uninstall` removes what it and the public installer of macOS put in place.

use anyhow::{Context, bail};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use sw8_platform::Private;
use sw8_protocol::Home;

/// Returns the exit code. `log`: the output is the log of an update, which the next daemon reads. Its last
/// line is `exit <code>`.
pub fn run(new: &Path, log: bool) -> i32 {
    // A CLI that it runs starts the next daemon, which would get our output too.
    sw8_platform::keep_stdio();
    let (code, last) = match install(new) {
        Ok(version) => (0, format!("installed {version}")),
        Err(e) => (1, format!("sw8shop: {e:#}")),
    };
    println!("{last}");
    if log {
        println!("exit {code}");
    }
    code
}

fn install(new: &Path) -> anyhow::Result<String> {
    let home = Home::from_env().context("set SW8SHOP_HOME or HOME")?;
    // Held until the official addons are updated: the next daemon starts its agents after that, so each
    // agent starts once, on the new addons.
    let folder = home.0.join("update");
    DirBuilder::new().recursive(true).private().create(&folder)?;
    let lock = File::options().create(true).truncate(false).write(true).open(folder.join("lock"))?;
    lock.lock()?;
    let user = env::home_dir().context("this user has no home folder")?;
    let (bin, apps) = (user.join(".local").join("bin"), user.join("Applications"));
    let program = |folder: &Path| sw8_platform::program(&folder.join("sw8shop"));
    let next = program(new).context("the release has no sw8shop for this computer")?;
    let cli = bin.join(next.file_name().unwrap_or_default());
    // The one that speaks the protocol of the running daemon, if one runs: the installed one, the one in the
    // app, or the new one.
    let old = [program(&bin), program(&apps.join("sw8shop.app/Contents/MacOS")), Some(next)]
        .into_iter()
        .flatten()
        .find(|old| quiet(old, &["daemon", "status"]).is_ok());
    let running = old.is_some();
    // No command starts the daemon there, so it would stay stopped. The daemon updates by itself.
    if running && ["SSH_CONNECTION", "SW8SHOP_TERMINAL"].iter().any(|name| env::var_os(name).is_some()) {
        bail!(
            "over SSH, or in an agent or a terminal of sw8shop, update with: sw8shop update. Install an own build \
             in a terminal outside sw8shop"
        );
    }
    remove_earlier(&bin, new);
    if let Some(old) = &old {
        quiet(old, &["daemon", "stop"]).context("the daemon does not stop")?;
    }
    let mut swap = Swap { aside: new.join(".earlier"), moved: vec![] };
    let done = swap.all(new, &bin, &apps).map_err(anyhow::Error::from).and_then(|()| match running {
        // Any command but `daemon status` and `daemon stop` starts the daemon. Its error may name a manual
        // step, and the last line carries it to the user.
        true => quiet(&cli, &["project", "ls"]),
        false => Ok(()),
    });
    if let Err(e) = done {
        swap.back();
        if running && !old.as_deref().is_some_and(|old| quiet(old, &["project", "ls"]).is_ok()) {
            bail!(
                "{e:#}, and the daemon is stopped: run any sw8shop command on this computer, or open the app"
            );
        }
        return Err(e);
    }
    if running && quiet(&cli, &["addon", "update"]).is_err() {
        println!("The official addons were not updated, update them with: sw8shop addon update");
    }
    // Windows does not remove a program that still runs, such as the window. The next install does.
    let _ = fs::remove_dir_all(new);
    let version = Command::new(&cli).arg("--version").stdin(Stdio::null()).output()?;
    Ok(String::from_utf8_lossy(&version.stdout).trim().to_owned())
}

#[cfg(not(windows))]
pub fn uninstall(home: &Home) -> anyhow::Result<()> {
    if env::var_os("SW8SHOP_TERMINAL").is_some() {
        bail!("this ends every agent and terminal of sw8shop: run it in a terminal outside sw8shop");
    }
    let user = env::home_dir().context("this user has no home folder")?;
    let (bin, app) = (user.join(".local/bin"), user.join("Applications/sw8shop.app"));
    let cli = bin.join("sw8shop");
    // A build from source would remove the installed one.
    let this = fs::canonicalize(env::current_exe()?)?;
    if ![&cli, &app.join("Contents/MacOS/sw8shop")]
        .iter()
        .any(|own| fs::canonicalize(own).is_ok_and(|own| own == this))
    {
        bail!("this is not the installed sw8shop, which is {}", cli.display());
    }
    sw8_platform::set_at_login(None).context("cannot remove the start at login")?;
    // Before the daemon stops: an open window would start the next one with the program in the app.
    match fs::remove_dir_all(&app) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("cannot remove {}", app.display()));
        }
        _ => {}
    }
    // The link that packaging/bootstrap.sh makes, and no other sw8shop.
    for folder in [user.join("bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()] {
        let link = folder.join("sw8shop");
        if fs::read_link(&link).is_ok_and(|to| to == cli) {
            fs::remove_file(&link).with_context(|| format!("cannot remove {}", link.display()))?;
        }
    }
    remove_earlier(&bin, Path::new(""));
    for file in [&bin.join("sw8shop-LICENSES.txt"), &cli] {
        match fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot remove {}", file.display()));
            }
            _ => {}
        }
    }
    match crate::stop_daemon(home) {
        Err(e) if !crate::not_running(&e) => {
            Err(e).context("sw8shop is removed, but its daemon still runs, until you restart this computer")
        }
        _ => Ok(()),
    }
}

/// Runs `program`. Its error is the last line that it printed, without `sw8shop: `.
fn quiet(program: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).output()?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let last = text.lines().rfind(|line| !line.trim().is_empty()).unwrap_or("it failed");
        bail!("{}", last.strip_prefix("sw8shop: ").unwrap_or(last));
    }
    Ok(())
}

/// What an earlier install or update left in `bin`: the folders of its files.
fn remove_earlier(bin: &Path, new: &Path) {
    for entry in fs::read_dir(bin).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(".sw8shop-") && entry.path() != new {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// What moved, so that a failure puts the earlier files back.
struct Swap {
    aside: PathBuf,
    /// From the new folder, to its place, and whether an earlier one was there.
    moved: Vec<(PathBuf, PathBuf, bool)>,
}

impl Swap {
    /// Each file of `new` over the installed one: `sw8shop.app` into `apps`, all others into `bin`. Each
    /// move is a rename, so a running program keeps its old file. Windows renames a program that runs, but
    /// does not replace it, so the earlier one moves aside first.
    fn all(&mut self, new: &Path, bin: &Path, apps: &Path) -> io::Result<()> {
        let names: Vec<_> =
            fs::read_dir(new)?.map(|entry| entry.map(|e| e.file_name())).collect::<Result<_, _>>()?;
        fs::create_dir(&self.aside)?;
        for name in names {
            let to = if name == "sw8shop.app" { apps } else { bin };
            fs::create_dir_all(to)?;
            let to = to.join(&name);
            let earlier = fs::symlink_metadata(&to).is_ok();
            if earlier {
                fs::rename(&to, self.aside.join(&name))?;
            }
            self.moved.push((new.join(&name), to.clone(), earlier));
            fs::rename(new.join(&name), &to)?;
        }
        Ok(())
    }

    fn back(&self) {
        for (from, to, earlier) in self.moved.iter().rev() {
            let _ = fs::rename(to, from);
            if let (true, Some(name)) = (earlier, to.file_name()) {
                let _ = fs::rename(self.aside.join(name), to);
            }
        }
    }
}
