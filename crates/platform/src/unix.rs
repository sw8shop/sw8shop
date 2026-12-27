use crate::{Private, Process};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, fcntl},
    libc,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::{
        signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, kill, killpg, sigaction},
        socket::{getsockopt, sockopt},
    },
    unistd::{AccessFlags, Pid, SysconfVar, access, getsid, setsid, sysconf},
};
pub use std::os::unix::net::{UnixListener, UnixStream};
use std::{
    env,
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io, mem,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
            process::{CommandExt, ExitStatusExt, parent_id},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::atomic::{AtomicI32, Ordering},
    thread,
    time::{Duration, SystemTime},
};

impl Private for OpenOptions {
    fn private(&mut self) -> &mut Self {
        self.mode(0o600)
    }
}

impl Private for DirBuilder {
    fn private(&mut self) -> &mut Self {
        self.mode(0o700)
    }
}

/// What `readable` can wait for.
pub type Source = File;

/// Waits until something can be read from one of them, also an end. Gives which, or `None` in time.
pub fn readable(sources: &[&dyn AsFd], time: Duration) -> io::Result<Option<usize>> {
    let time = PollTimeout::try_from(time).unwrap_or(PollTimeout::MAX);
    let mut fds: Vec<_> = sources.iter().map(|fd| PollFd::new(fd.as_fd(), PollFlags::POLLIN)).collect();
    loop {
        match poll(&mut fds, time) {
            Err(Errno::EINTR) => {}
            ready => {
                ready?;
                return Ok(fds.iter().position(|fd| fd.any().unwrap_or(true)));
            }
        }
    }
}

/// Stdin for `readable`, and stdout, both without a buffer.
pub fn stdio() -> io::Result<(Source, File)> {
    let (input, output) = (io::stdin(), io::stdout());
    Ok((input.as_fd().try_clone_to_owned()?.into(), output.as_fd().try_clone_to_owned()?.into()))
}

/// Starts the program in its own group with these as its stdin and stdout. `command` keeps copies of them.
pub fn spawn_between(command: &mut Command, input: UnixStream, output: UnixStream) -> io::Result<Child> {
    own_group(command).stdin(OwnedFd::from(input)).stdout(OwnedFd::from(output)).spawn()
}

/// The program leads a group of its own, for `Group::of`.
pub(crate) fn own_group(command: &mut Command) -> &mut Command {
    command.process_group(0)
}

/// A program from `own_group` with everything that it started.
pub struct Group(Pid);

impl Group {
    /// `leader`: its pid.
    pub fn of(leader: u32) -> io::Result<Group> {
        Ok(Group(Pid::from_raw(leader as i32)))
    }

    /// Nobody may have waited for the leader before: until then no other process can get its pid.
    pub fn kill(&self) {
        // It fails if nothing of the group is left.
        let _ = killpg(self.0, Signal::SIGKILL);
    }
}

/// Whether a child ended. It stays a zombie, so nobody else gets its pid.
pub fn ended(child: u32) -> io::Result<bool> {
    // SAFETY: plain data that the system fills. Zero is valid for it.
    let (result, found) = unsafe {
        let mut info: libc::siginfo_t = mem::zeroed();
        let options = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
        (libc::waitid(libc::P_PID, child as libc::id_t, &raw mut info, options), info.si_pid())
    };
    match Errno::result(result) {
        Ok(_) => Ok(found == child as i32),
        Err(Errno::EINTR) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Every process that is not a zombie.
pub fn processes() -> io::Result<Vec<Process>> {
    let out = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,ppid=,stat=,command="])
        .env("LC_ALL", "C")
        .output()?;
    let all: Vec<_> = String::from_utf8_lossy(&out.stdout).lines().filter_map(parse).collect();
    if !out.status.success() || all.is_empty() {
        return Err(io::Error::other("ps gave no process list"));
    }
    Ok(all.into_iter().filter(|(stat, _)| !stat.starts_with('Z')).map(|(_, process)| process).collect())
}

/// The state and the process.
fn parse(line: &str) -> Option<(String, Process)> {
    let words: Vec<_> = line.split_ascii_whitespace().collect();
    let (head, command) = words.split_at_checked(3)?;
    let process =
        Process { pid: head[0].parse().ok()?, ppid: head[1].parse().ok()?, command: command.join(" ") };
    Some((head[2].to_owned(), process))
}

pub(crate) fn in_session(pid: u32, leader: u32) -> bool {
    getsid(Some(Pid::from_raw(pid as i32))) == Ok(Pid::from_raw(leader as i32))
}

/// The file if it is a program.
pub fn program(file: &Path) -> Option<PathBuf> {
    (file.is_file() && access(file, AccessFlags::X_OK).is_ok()).then(|| file.into())
}

/// The files of a release that run here: sw8shop builds no others.
pub const TARGET: &str = "macos-arm64";

/// A console program that a window starts gets no console window of its own.
pub fn no_window(command: &mut Command) -> &mut Command {
    command
}

/// When a process started, or up to a second before.
pub fn started(pid: u32) -> io::Result<SystemTime> {
    let out = Command::new("/bin/ps").args(["-o", "etime=", "-p", &pid.to_string()]).output()?;
    age(String::from_utf8_lossy(&out.stdout).trim())
        .and_then(|age| SystemTime::now().checked_sub(age + Duration::from_secs(1)))
        .ok_or_else(|| io::Error::other(format!("ps does not say when process {pid} started")))
}

/// `[[days-]hours:]minutes:seconds`.
fn age(text: &str) -> Option<Duration> {
    let (days, time) = text.split_once('-').unwrap_or(("0", text));
    let parts = time.split(':').map(|part| part.parse().ok()).collect::<Option<Vec<u64>>>()?;
    let seconds = parts.iter().fold(0, |all, part| all * 60 + part);
    Some(Duration::from_secs(days.parse::<u64>().ok()? * 86_400 + seconds))
}

/// Asks a process of this user to end.
pub fn end(pid: u32) -> io::Result<()> {
    Ok(kill(Pid::from_raw(pid as i32), Signal::SIGTERM)?)
}

/// `curl`, `tar` or `ssh-keygen` of the system.
pub fn system(name: &str) -> Command {
    Command::new(Path::new("/usr/bin").join(name))
}

/// The short name of this computer.
pub fn hostname() -> io::Result<String> {
    let name = Command::new("hostname").arg("-s").output()?;
    Ok(String::from_utf8_lossy(&name.stdout).trim().into())
}

/// Where this user's SSH keys and `known_hosts` are.
pub fn ssh_folder() -> io::Result<PathBuf> {
    let home = env::home_dir().ok_or_else(|| io::Error::other("this user has no home folder"))?;
    Ok(home.join(".ssh"))
}

/// Where the SSH server of this computer finds the keys of this user.
pub fn authorized_keys() -> io::Result<PathBuf> {
    Ok(ssh_folder()?.join("authorized_keys"))
}

/// The names under which other computers may find this one, the likeliest first.
pub fn names() -> Vec<String> {
    // macOS announces this one on the local network.
    let short = system_name("LocalHostName").or_else(|| hostname().ok());
    short.map(|name| format!("{name}.local")).into_iter().collect()
}

/// The name of this computer for people, such as "Ada’s Mac mini".
pub fn computer_name() -> String {
    system_name("ComputerName").or_else(|| hostname().ok()).unwrap_or_default()
}

fn system_name(which: &str) -> Option<String> {
    let out = Command::new("/usr/sbin/scutil").args(["--get", which]).output().ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// The rights that the SSH server asks for, on a new file of keys. `Private` gives them here.
pub fn seal_keys(_: &Path) -> io::Result<()> {
    Ok(())
}

/// From now on a signal that asks this process to end goes to this child instead. 0 is no child.
pub fn pass_signals_to(child: u32) -> io::Result<()> {
    static CHILD: AtomicI32 = AtomicI32::new(0);
    extern "C" fn pass_on(signal: i32) {
        let child = CHILD.load(Ordering::Relaxed);
        // Pid 0 would be the whole process group.
        if child > 0
            && let Ok(signal) = Signal::try_from(signal)
        {
            let _ = kill(Pid::from_raw(child), signal);
        }
    }
    CHILD.store(child as i32, Ordering::Relaxed);
    // The child does not inherit a handler, as it would an ignored signal.
    let pass = SigAction::new(SigHandler::Handler(pass_on), SaFlags::SA_RESTART, SigSet::empty());
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        // SAFETY: the handler only reads an atomic and calls kill, which is async-signal-safe.
        unsafe { sigaction(signal, &pass) }?;
    }
    Ok(())
}

/// What a shell gives for this end of a program.
pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// Asks the process at the other end of a socket of this computer to end.
pub fn end_peer(stream: &UnixStream) -> io::Result<()> {
    let pid = getsockopt(stream, sockopt::LocalPeerPid)?;
    Ok(kill(Pid::from_raw(pid), Signal::SIGTERM)?)
}

/// This process has more rights than the user's other programs.
pub fn raised() -> bool {
    false
}

/// Call it before the start of a program that outlives this one. A program gets only the files of its own
/// here.
pub fn keep_stdio() {}

/// The program gets its own session and none of our descriptors, so it can outlive us.
pub fn apart(command: &mut Command) -> &mut Command {
    // The limit can be "unlimited". Descriptors above this number are not realistic.
    let max_fd = sysconf(SysconfVar::OPEN_MAX).ok().flatten().unwrap_or(65536).min(65536) as i32;
    // SAFETY: only setsid and fcntl run between fork and exec, both async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            setsid()?;
            // macOS cannot accept a socket and set close-on-exec in one step, so our own
            // descriptors can leak too, not only those of our starter.
            for fd in 3..max_fd {
                let _ = fcntl(BorrowedFd::borrow_raw(fd), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC));
            }
            Ok(())
        })
    }
}

/// macOS counts a program under the app that started it, for the firewall and for permissions. This starts the
/// running program once more, with the same pid, arguments and files, and then it counts as itself.
#[cfg(target_os = "macos")]
pub fn count_as_itself() -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, ptr};
    // Private functions of macOS, which Terminal and browsers use for this. No public one does it.
    unsafe extern "C" {
        fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
        fn responsibility_spawnattrs_setdisclaim(
            attributes: *mut libc::posix_spawnattr_t,
            disclaim: libc::c_int,
        ) -> libc::c_int;
    }
    let own = std::process::id() as libc::pid_t;
    // SAFETY: it only takes a number.
    if unsafe { responsibility_get_pid_responsible_for_pid(own) } == own {
        return Ok(());
    }
    let program = CString::new(env::current_exe()?.as_os_str().as_bytes())?;
    let arguments = env::args_os().map(|a| CString::new(a.as_bytes())).collect::<Result<Vec<_>, _>>()?;
    let mut arguments: Vec<_> = arguments.iter().map(|a| a.as_ptr().cast_mut()).collect();
    arguments.push(ptr::null_mut());
    // SAFETY: the strings and the attributes live through the call, and the environment is the process's own.
    let error = unsafe {
        let mut attributes = mem::zeroed();
        libc::posix_spawnattr_init(&mut attributes);
        responsibility_spawnattrs_setdisclaim(&mut attributes, 1);
        libc::posix_spawnattr_setflags(&mut attributes, libc::POSIX_SPAWN_SETEXEC as _);
        let environment = *libc::_NSGetEnviron();
        libc::posix_spawn(
            ptr::null_mut(),
            program.as_ptr(),
            ptr::null(),
            &attributes,
            arguments.as_ptr(),
            environment,
        )
    };
    Err(io::Error::from_raw_os_error(error))
}

/// Only macOS counts otherwise.
#[cfg(not(target_os = "macos"))]
pub fn count_as_itself() -> io::Result<()> {
    Ok(())
}

/// The file from which macOS starts sw8shop when the user logs in.
#[cfg(target_os = "macos")]
fn login_entry() -> io::Result<PathBuf> {
    let user = env::home_dir().ok_or_else(|| io::Error::other("this user has no home folder"))?;
    Ok(user.join("Library/LaunchAgents/com.sw8shop.login.plist"))
}

/// If the system starts sw8shop when the user logs in. `None`: it cannot here.
#[cfg(target_os = "macos")]
pub fn at_login() -> Option<bool> {
    use std::{
        ffi::{CStr, c_char, c_void},
        os::unix::ffi::OsStrExt,
        ptr,
    };
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *const c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            path: *const u8,
            length: isize,
            folder: u8,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }
    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}
    /// `SMAppServiceStatusRequiresApproval`: the user turned it off in System Settings.
    const OFF_THERE: isize = 2;
    const CLASS: &CStr = c"SMAppService";
    const STATUS: &CStr = c"statusForLegacyURL:";

    let entry = login_entry().ok()?;
    if !entry.exists() {
        return Some(false);
    }
    let path = entry.as_os_str().as_bytes();
    // SAFETY: `path` lives through the call, a CFURL is an NSURL, and the method takes one and returns an
    // NSInteger. macOS 12 has no such class, and no such switch.
    let status = unsafe {
        let class = objc_getClass(CLASS.as_ptr());
        let url = CFURLCreateFromFileSystemRepresentation(ptr::null(), path.as_ptr(), path.len() as isize, 0);
        if class.is_null() || url.is_null() {
            return Some(true);
        }
        let send: unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> isize =
            mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let pool = objc_autoreleasePoolPush();
        let status = send(class, sel_registerName(STATUS.as_ptr()), url);
        objc_autoreleasePoolPop(pool);
        CFRelease(url);
        status
    };
    Some(status != OFF_THERE)
}

/// Lets the system start `program` in the background when the user logs in, or nothing. Returns what the
/// system then has: the user can have turned it off there.
#[cfg(target_os = "macos")]
pub fn set_at_login(program: Option<&Path>) -> io::Result<bool> {
    let entry = login_entry()?;
    let Some(program) = program else {
        return match fs::remove_file(&entry) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(false),
        };
    };
    let program = program.to_str().ok_or_else(|| io::Error::other("the path of sw8shop is not Unicode"))?;
    let program = program.replace('&', "&amp;").replace('<', "&lt;");
    // The command starts the daemon and ends, and launchd must not end the daemon with it.
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>com.sw8shop.login</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>project</string>
		<string>ls</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>AbandonProcessGroup</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#
    );
    // macOS tells the user of each new entry, so the same one stays.
    if fs::read_to_string(&entry).ok().as_deref() != Some(&text) {
        fs::create_dir_all(entry.parent().unwrap_or(&entry))?;
        fs::write(&entry, text)?;
    }
    Ok(at_login() == Some(true))
}

#[cfg(not(target_os = "macos"))]
pub fn at_login() -> Option<bool> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn set_at_login(_: Option<&Path>) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Becomes this program, with the same pid. Returns only an error.
pub fn become_program(command: &mut Command) -> io::Error {
    command.exec()
}

/// The terminal asks its programs to end, and gives them a moment for it.
pub struct Ending(SigSet);

impl Ending {
    /// From now on this process does not end by itself then. Call it before the first other thread.
    pub fn watch() -> io::Result<Ending> {
        let mut signals = SigSet::empty();
        signals.add(Signal::SIGHUP);
        signals.add(Signal::SIGTERM);
        signals.thread_block()?;
        Ok(Ending(signals))
    }

    pub fn wait(self) {
        let _ = self.0.wait();
    }
}

/// The process that started this one.
pub struct Parent(u32);

impl Parent {
    pub fn now() -> io::Result<Parent> {
        Ok(Parent(parent_id()))
    }

    /// Returns when it has ended.
    pub fn wait(self) {
        while parent_id() == self.0 {
            thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(feature = "tokio")]
pub use tokio::net::{UnixListener as Listener, UnixStream as Stream};

/// For the programs of this user only.
#[cfg(feature = "tokio")]
pub fn listen(path: &Path) -> io::Result<Listener> {
    let listener = Listener::bind(path)?;
    fs::set_permissions(path, PermissionsExt::from_mode(0o600))?;
    Ok(listener)
}

/// Ends when the system or the user asks this process to end: SIGTERM or SIGINT.
#[cfg(feature = "tokio")]
pub fn asked_to_end() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut terminate, mut interrupt) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
}

/// Makes the names in a folder durable, after a rename into it.
pub fn sync_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

/// A file of a package that runs.
pub fn runs(info: &Metadata, _: &Path) -> bool {
    info.permissions().mode() & 0o100 != 0
}

/// After the copy of a file of a package: programs stay programs, but never with the rights of another user.
pub fn copy_rights(info: &Metadata, to: &Path) -> io::Result<()> {
    fs::set_permissions(to, fs::Permissions::from_mode(info.permissions().mode() & 0o755 | 0o600))
}

/// To the Trash of its volume, where the user can put it back. `/usr/bin/trash` comes with macOS 15.
pub fn trash(path: &Path) -> io::Result<()> {
    let output = Command::new("/usr/bin/trash").arg(path).output()?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    // Its log line has the reason in quotes, after the time, the process and the error domain.
    Err(io::Error::other(said.split('"').nth(1).unwrap_or(said.trim()).to_owned()))
}

/// For `Group::of`, from a process that runs apart: the program leads a group of its own and gets none of
/// our descriptors.
pub fn apart_in_group(command: &mut Command) -> &mut Command {
    apart(command)
}
