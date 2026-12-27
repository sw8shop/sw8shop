//! What macOS and Windows do differently. Both modules give the same names, and the rest of sw8shop uses
//! only these.

#[cfg(feature = "folder")]
pub mod folder;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use std::collections::HashSet;

/// Of a new file or folder: only this user reads and writes it.
pub trait Private {
    fn private(&mut self) -> &mut Self;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub ppid: u32,
    /// The command line on macOS, the name of the program on Windows.
    pub command: String,
}

/// The descendants of `root` and, on macOS, what else is in its session, without `root`. A process that
/// left both before this call is not found.
pub fn below(root: u32, all: &[Process]) -> Vec<Process> {
    let mut found: HashSet<u32> = all.iter().map(|p| p.pid).filter(|pid| in_session(*pid, root)).collect();
    found.insert(root);
    loop {
        let before = found.len();
        found.extend(all.iter().filter(|p| found.contains(&p.ppid)).map(|p| p.pid).collect::<Vec<_>>());
        if found.len() == before {
            break;
        }
    }
    all.iter().filter(|p| p.pid != root && found.contains(&p.pid)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::Shutdown,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    const SHORT: Duration = Duration::from_millis(50);

    #[cfg(feature = "tokio")]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_async_socket_serves_many_clients() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let folder = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
        let path = folder.join(format!("sw8-listen-{}", std::process::id()));
        let listener = listen(&path).unwrap();
        let clients: Vec<_> = (0..20u8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut stream = UnixStream::connect(path).unwrap();
                    stream.write_all(&vec![n; 1 << 20]).unwrap();
                    stream.shutdown(Shutdown::Write).unwrap();
                    let mut all = vec![];
                    stream.read_to_end(&mut all).unwrap();
                    assert!(all.len() == 1 << 20 && all.iter().all(|b| *b == n));
                })
            })
            .collect();
        for _ in 0..20 {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut all = vec![];
                stream.read_to_end(&mut all).await.unwrap();
                stream.write_all(&all).await.unwrap();
            });
        }
        tokio::task::spawn_blocking(|| clients.into_iter().for_each(|c| c.join().unwrap())).await.unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn readable_sees_bytes_and_an_end() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let (c, d) = UnixStream::pair().unwrap();
        assert_eq!(readable(&[&a, &c], SHORT).unwrap(), None);
        b.write_all(b"x").unwrap();
        assert_eq!(readable(&[&c, &a], SHORT).unwrap(), Some(1));
        drop(d);
        assert_eq!(readable(&[&c], SHORT).unwrap(), Some(0));
    }

    #[test]
    fn a_program_runs_between_two_sockets() {
        let (mut to, input) = UnixStream::pair().unwrap();
        let (mut from, output) = UnixStream::pair().unwrap();
        // Both print what they read.
        let mut echo = Command::new(if cfg!(windows) { "findstr" } else { "cat" });
        echo.args(cfg!(windows).then_some("^"));
        let mut child = spawn_between(&mut echo, input, output).unwrap();
        let _group = Group::of(child.id()).unwrap();
        // It has copies of the sockets.
        drop(echo);
        to.write_all(b"a\nb\n").unwrap();
        to.shutdown(Shutdown::Write).unwrap();
        child.wait().unwrap();
        // Its end is an end for who writes to it.
        assert_eq!(to.read(&mut [0]).unwrap(), 0);
        let mut text = [0; 8];
        let n = from.read(&mut text).unwrap();
        assert_eq!(String::from_utf8_lossy(&text[..n]).replace('\r', ""), "a\nb\n");
    }

    #[test]
    fn a_group_ends_at_once() {
        let mut sleep = Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        sleep.args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"] });
        let mut child = own_group(&mut sleep).stdout(Stdio::null()).spawn().unwrap();
        let group = Group::of(child.id()).unwrap();
        assert!(!ended(child.id()).unwrap());
        assert!(below(std::process::id(), &processes().unwrap()).iter().any(|p| p.pid == child.id()));
        let start = Instant::now();
        group.kill();
        child.wait().unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_group_has_what_the_program_started_first() {
        let mut shell = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        // The `&` keeps the shell, which would become the last program otherwise.
        shell.args(if cfg!(windows) {
            ["/c", "ping -n 30 127.0.0.1 & rem"]
        } else {
            ["-c", "sleep 30 & wait"]
        });
        let mut child = own_group(&mut shell).stdout(Stdio::null()).spawn().unwrap();
        // Long enough to start the other program, if it runs before the group is there.
        std::thread::sleep(Duration::from_millis(500));
        let group = Group::of(child.id()).unwrap();
        let started = || below(child.id(), &processes().unwrap());
        let end = Instant::now() + Duration::from_secs(10);
        while started().is_empty() {
            assert!(Instant::now() < end, "it started nothing");
        }
        let pids: Vec<u32> = started().iter().map(|p| p.pid).collect();
        group.kill();
        child.wait().unwrap();
        while processes().unwrap().iter().any(|p| pids.contains(&p.pid)) {
            assert!(Instant::now() < end, "{pids:?} live on");
        }
    }

    #[test]
    fn the_system_has_what_the_daemon_runs() {
        for name in ["curl", "tar", "ssh-keygen"] {
            assert!(system(name).arg("--version").output().is_ok(), "{name}");
        }
        assert!(!hostname().unwrap().is_empty());
    }

    #[test]
    fn a_closed_socket_keeps_what_it_sent() {
        for size in [5, 100_000] {
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.write_all(&vec![7; size.min(5)]).unwrap();
            let writer = std::thread::spawn(move || {
                let _ = a.write_all(&vec![7; size - 5]);
            });
            std::thread::sleep(SHORT);
            let mut all = vec![];
            b.read_to_end(&mut all).unwrap();
            writer.join().unwrap();
            assert_eq!(all.len(), size);
        }
    }

    #[test]
    fn a_program_that_ended_has_an_empty_group() {
        let mut none = Command::new(if cfg!(windows) { "findstr" } else { "cat" });
        let mut child =
            own_group(none.args(cfg!(windows).then_some("^"))).stdin(Stdio::null()).spawn().unwrap();
        let group = Group::of(child.id()).unwrap();
        let start = Instant::now();
        while !ended(child.id()).unwrap() {
            assert!(start.elapsed() < Duration::from_secs(10), "it runs on");
            std::thread::sleep(Duration::from_millis(10));
        }
        group.kill();
        assert!(child.wait().is_ok());
    }

    #[test]
    #[ignore = "the program of the test below"]
    fn leave_a_program_behind() {
        let count = if cfg!(windows) { "-n" } else { "-c" };
        let mut stays = Command::new("ping");
        stays
            .args([count, "5", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        println!("pid={}.", apart(&mut stays).spawn().unwrap().id());
    }

    /// On Windows it needs a starter outside every job, so not a session of ssh.
    #[test]
    fn a_program_apart_outlives_our_group_and_does_not_hold_our_output_open() {
        let start = Instant::now();
        let mut own = Command::new(std::env::current_exe().unwrap());
        own.args(["tests::leave_a_program_behind", "--exact", "--ignored", "--nocapture"])
            .stdout(Stdio::piped());
        let child = own_group(&mut own).spawn().unwrap();
        let group = Group::of(child.id()).unwrap();
        let said = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        group.kill();
        let pid: u32 = said.split_once("pid=").unwrap().1.split_once('.').unwrap().0.parse().unwrap();
        assert!(processes().unwrap().iter().any(|p| p.pid == pid), "it ended with the group: {said}");
    }

    #[test]
    #[ignore = "the program of the test below"]
    fn answer_until_the_end() {
        let listener = UnixListener::bind(std::env::var_os("SW8_TEST_SOCKET").unwrap()).unwrap();
        let _client = listener.accept().unwrap();
        std::thread::sleep(Duration::from_secs(10));
    }

    #[test]
    fn the_program_behind_a_socket_ends() {
        let folder = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
        let path = folder.join(format!("sw8-peer-{}", std::process::id()));
        let mut own = Command::new(std::env::current_exe().unwrap());
        own.args(["tests::answer_until_the_end", "--exact", "--ignored"]).env("SW8_TEST_SOCKET", &path);
        let mut child = own.stdout(Stdio::null()).spawn().unwrap();
        let start = Instant::now();
        let stream = loop {
            match UnixStream::connect(&path) {
                Ok(stream) => break stream,
                Err(e) => assert!(start.elapsed() < Duration::from_secs(5), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        end_peer(&stream).unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(start.elapsed() < Duration::from_secs(8), "it ended by itself");
        std::fs::remove_file(path).unwrap();
    }
}
