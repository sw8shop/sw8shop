//! Runs a program of a package or the updater once, with a limit for its time and its output.

use crate::{Result, internal};
use std::{ffi::OsStr, path::PathBuf, process::Stdio, time::Duration};
use sw8_protocol::client::{Error, ErrorCode};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::{sleep, timeout},
};

/// A program that never ends would keep its caller waiting, and `project off` waits for its permit.
pub const LONGEST_RUN: Duration = Duration::from_secs(10);
/// Of an action that its manifest calls slow.
pub const LONGEST_SLOW_RUN: Duration = Duration::from_secs(30);
/// Each of stdout and stderr is read whole into memory.
const MOST_OUTPUT: u64 = 1 << 20;

/// The process group of a child. Nobody may have waited for the child before this is dropped:
/// until then no other process can get its pid.
pub struct Group(sw8_platform::Group);

impl Group {
    /// From `apart_in_group`.
    pub fn of(child: &Child) -> Result<Group> {
        sw8_platform::Group::of(pid(child)?).map(Group).map_err(internal)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.0.kill();
    }
}

fn pid(child: &Child) -> Result<u32> {
    child.id().ok_or_else(|| internal("the child has no pid"))
}

/// The program leads its own process group, and that group ends with it, also on an error and when
/// the daemon stops. A process that left the group can go on, but nobody waits for it longer than
/// the limit. `permit` is kept until the program is gone.
pub async fn run(command: Command, input: Vec<u8>, permit: impl Send + 'static) -> Result<String> {
    run_for(LONGEST_RUN, command, input, permit).await
}

pub async fn run_for(
    limit: Duration,
    mut command: Command,
    input: Vec<u8>,
    permit: impl Send + 'static,
) -> Result<String> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
    let pid = pid(&child)?;
    let group = Group::of(&child)?;
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(internal("the child has no pipes"));
    };
    let write = async move {
        // A program does not have to read it.
        let _ = stdin.write_all(&input).await;
        Ok(())
    };
    let end = async {
        // tokio would free the pid.
        while !sw8_platform::ended(pid).map_err(internal)? {
            sleep(Duration::from_millis(5)).await;
        }
        // What it left behind can hold the pipes open.
        drop(group);
        Ok(())
    };
    let work = async { tokio::try_join!(read(stdout, "stdout"), read(stderr, "stderr"), write, end) };
    let outcome = timeout(limit, work).await;
    // The group is dead now in each case, and only now the pid can become free.
    let waiter = tokio::spawn(async move {
        let status = child.wait().await;
        drop(permit);
        status
    });
    let Ok(outcome) = outcome else {
        let seconds = limit.as_secs();
        return Err(failed(format!(
            "it did not end and close its output in {seconds} seconds, so it was stopped"
        )));
    };
    let (stdout, stderr, (), ()) = outcome?;
    let status = waiter.await.map_err(internal)?.map_err(internal)?;
    if !status.success() {
        // A terminal that shows the error would act on a control character.
        let all = String::from_utf8_lossy(&stderr);
        let shown: String = all.trim().chars().filter(|c| *c == '\n' || !c.is_control()).collect();
        return Err(failed(if shown.is_empty() { status.to_string() } else { shown }));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

fn failed(message: String) -> Error {
    Error::new(ErrorCode::ActionFailed, message)
}

async fn read(from: impl AsyncRead + Unpin, name: &str) -> Result<Vec<u8>> {
    let mut all = vec![];
    from.take(MOST_OUTPUT + 1).read_to_end(&mut all).await.map_err(internal)?;
    match all.len() as u64 > MOST_OUTPUT {
        true => Err(failed(format!("more than {MOST_OUTPUT} bytes on {name}, so it was stopped"))),
        false => Ok(all),
    }
}

/// Finds a program that has only a name. An entry of `path` that is not absolute would lead into
/// the project, so it does not count.
pub fn find(program: &str, path: Option<&OsStr>) -> Result<PathBuf> {
    std::env::split_paths(path.unwrap_or_default())
        .filter(|folder| folder.is_absolute())
        .find_map(|folder| sw8_platform::program(&folder.join(program)))
        .ok_or_else(|| {
            Error::new(ErrorCode::SpawnFailed, format!("no program {program:?} in the PATH of the daemon"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_never_found_in_the_project() {
        // `cargo test` runs in the folder of the crate.
        std::fs::metadata("Cargo.toml").unwrap();
        let find = |program, path: &str| find(program, Some(OsStr::new(path)));
        // Both name a program of the system, its folder, and a file there that is no program.
        let (cat, bin, text) = match cfg!(windows) {
            true => ("findstr", r"C:\Windows\System32", "drivers/etc/hosts"),
            false => ("cat", "/bin", "../etc/hosts"),
        };
        let path = std::env::join_paths([".", "", "bin", bin]).unwrap();
        assert!(find(cat, path.to_str().unwrap()).unwrap().starts_with(bin));
        assert!(super::find(cat, None).is_err());
        let here = std::env::current_dir().unwrap();
        // Relative entries, a file that is not a program, and a folder.
        for (program, path) in
            [(cat, "../../../../../../../../bin"), (text, bin), ("src", here.to_str().unwrap())]
        {
            assert_eq!(find(program, path).unwrap_err().code, ErrorCode::SpawnFailed, "{program}");
        }
    }
}
