use crate::{Private, Process};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{DirBuilder, File, Metadata, OpenOptions},
    io, mem,
    net::Shutdown,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle, RawHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{self, Child, Command, ExitStatus, Stdio},
    ptr,
    sync::{
        OnceLock,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, SystemTime},
};
pub use uds_windows::{UnixListener, UnixStream};
use windows_sys::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, FILETIME, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        SetHandleInformation, WAIT_OBJECT_0,
    },
    Networking::WinSock::{POLLRDNORM, SOCKET_ERROR, WSAIoctl, WSAPOLLFD, WSAPoll},
    Security::{
        GetTokenInformation, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenElevation, TokenElevationType,
        TokenElevationTypeFull, TokenElevationTypeLimited,
    },
    Storage::FileSystem::GetDriveTypeW,
    System::{
        Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, GetStdHandle, STD_ERROR_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
        },
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
            TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
            SetInformationJobObject, TerminateJobObject,
        },
        Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
        },
        SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW},
        Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess,
            GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, OpenProcessToken, OpenThread,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
        },
        WindowsProgramming::DRIVE_FIXED,
    },
    UI::{
        Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NO_UI, GetUserProfileDirectoryW, SEE_MASK_FLAG_NO_UI,
            SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SHFileOperationW,
            ShellExecuteExW,
        },
        WindowsAndMessaging::{GetForegroundWindow, SW_HIDE},
    },
};

/// `_WSAIOR(IOC_VENDOR, 256)` of afunix.h, which windows-sys does not have.
const SIO_AF_UNIX_GETPEERPID: u32 = 0x5800_0100;

// Files below the user's profile get its access list, which names only the user, SYSTEM and the
// administrators.
impl Private for OpenOptions {
    fn private(&mut self) -> &mut Self {
        self
    }
}

impl Private for DirBuilder {
    fn private(&mut self) -> &mut Self {
        self
    }
}

/// What `readable` can wait for: only a socket.
pub type Source = UnixStream;

/// Waits until something can be read from one of them, also an end. Gives which, or `None` in time.
pub fn readable(sources: &[&dyn AsRawSocket], time: Duration) -> io::Result<Option<usize>> {
    let poll =
        |s: &&dyn AsRawSocket| WSAPOLLFD { fd: s.as_raw_socket() as _, events: POLLRDNORM, revents: 0 };
    let mut fds: Vec<_> = sources.iter().map(poll).collect();
    let time = i32::try_from(time.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: the sockets are borrowed, so they are open, and the length is the one of the array.
    match unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, time) } {
        SOCKET_ERROR => Err(io::Error::last_os_error()),
        _ => Ok(fds.iter().position(|fd| fd.revents != 0)),
    }
}

/// Stdin for `readable`, and stdout, both without a buffer.
pub fn stdio() -> io::Result<(Source, File)> {
    let mut input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
    let (ours, mut theirs) = UnixStream::pair()?;
    // Stdin is a pipe, and Windows waits only for sockets.
    thread::Builder::new().name("stdin".into()).spawn(move || {
        let _ = io::copy(&mut input, &mut theirs);
        let _ = theirs.shutdown(Shutdown::Both);
    })?;
    Ok((ours, io::stdout().as_handle().try_clone_to_owned()?.into()))
}

/// Starts the program in its own group with these as its stdin and stdout.
pub fn spawn_between(command: &mut Command, input: UnixStream, mut output: UnixStream) -> io::Result<Child> {
    let mut child = own_group(command).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        unreachable!("both are pipes");
    };
    // A program expects pipes and not sockets here.
    let mut from = input.try_clone()?;
    thread::Builder::new().name("to program".into()).spawn(move || {
        let _ = io::copy(&mut from, &mut stdin);
    })?;
    thread::Builder::new().name("from program".into()).spawn(move || {
        let _ = io::copy(&mut stdout, &mut output);
        // Its end is the end of both, as when the program itself had the sockets.
        let _ = input.shutdown(Shutdown::Both);
    })?;
    Ok(child)
}

/// The program gets no console window. It runs from `Group::of` on, so that all that it starts is in the
/// group.
pub(crate) fn own_group(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
}

/// A program from `own_group` with everything that it starts. The drop ends what is left.
pub struct Group(OwnedHandle);

impl Group {
    /// Lets the program from `own_group` run. `leader`: the pid of a child that nobody has waited for.
    pub fn of(leader: u32) -> io::Result<Group> {
        let group = Group::empty()?;
        let process = open(leader, PROCESS_SET_QUOTA | PROCESS_TERMINATE)?;
        // SAFETY: plain calls with open handles, and `thread` is data for which zero is valid, with its
        // size as the calls want it.
        unsafe {
            if AssignProcessToJobObject(group.as_raw_handle(), process.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            // A program that did not run yet has one thread.
            let all = owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
            let mut thread: THREADENTRY32 = mem::zeroed();
            thread.dwSize = size_of_val(&thread) as u32;
            let mut more = Thread32First(all.as_raw_handle(), &mut thread);
            while more != 0 && thread.th32OwnerProcessID != leader {
                more = Thread32Next(all.as_raw_handle(), &mut thread);
            }
            let thread = owned(OpenThread(THREAD_SUSPEND_RESUME, 0, thread.th32ThreadID))?;
            if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(group)
    }

    /// For a program that gets the group at its start, as the job of its attributes.
    pub fn empty() -> io::Result<Group> {
        // SAFETY: plain calls with open handles, and `limits` is data for which zero is valid.
        unsafe {
            let job = CreateJobObjectW(ptr::null(), ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
            // Codex starts its shared server, which must outlive every terminal, with the flag to leave.
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let size = size_of_val(&limits) as u32;
            let limits = (&raw const limits).cast();
            if SetInformationJobObject(job.as_raw_handle(), JobObjectExtendedLimitInformation, limits, size)
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Group(job))
        }
    }

    /// The pids of the programs that still run, at most 1024 of them.
    pub fn alive(&self) -> Vec<i32> {
        #[repr(C)]
        struct List {
            assigned: u32,
            listed: u32,
            pids: [usize; 1024],
        }
        let mut list = List { assigned: 0, listed: 0, pids: [0; 1024] };
        let (size, none) = (size_of_val(&list) as u32, ptr::null_mut());
        // SAFETY: the handle is open, and `list` has the layout and the size that the call fills. It
        // gives an error when there are more, with the first ones in the list.
        unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size,
                none,
            )
        };
        list.pids[..list.listed as usize].iter().map(|pid| *pid as i32).collect()
    }

    pub fn kill(&self) {
        // SAFETY: the handle is open. It fails if nothing of the group is left.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

impl AsRawHandle for Group {
    fn as_raw_handle(&self) -> RawHandle {
        self.0.as_raw_handle()
    }
}

fn open(pid: u32, rights: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a plain call, and nobody else owns the new handle.
    unsafe { owned(OpenProcess(rights, 0, pid)) }
}

/// The result of a call that gives a new handle.
///
/// # Safety
/// Nobody else owns the handle.
unsafe fn owned(handle: RawHandle) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the caller says it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Whether a child ended. Its handle keeps the pid from being reused.
pub fn ended(child: u32) -> io::Result<bool> {
    let child = open(child, PROCESS_SYNCHRONIZE)?;
    // SAFETY: the handle is open.
    Ok(unsafe { WaitForSingleObject(child.as_raw_handle(), 0) } == WAIT_OBJECT_0)
}

// The pid of a parent that ended can belong to a new process, which then gets its children.
// Compare the start times if that is seen.
pub fn processes() -> io::Result<Vec<Process>> {
    // SAFETY: the handle is open while it is used, and `entry` is data for which zero is valid, with its
    // size as the calls want it.
    unsafe {
        let list = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0))?;
        let mut entry: PROCESSENTRY32W = mem::zeroed();
        entry.dwSize = size_of_val(&entry) as u32;
        let mut all = vec![];
        let mut more = Process32FirstW(list.as_raw_handle(), &mut entry);
        while more != 0 {
            let name = entry.szExeFile.split(|c| *c == 0).next().unwrap_or_default();
            all.push(Process {
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                command: OsString::from_wide(name).to_string_lossy().into_owned(),
            });
            more = Process32NextW(list.as_raw_handle(), &mut entry);
        }
        Ok(all)
    }
}

/// Windows has no sessions of processes.
pub(crate) fn in_session(_: u32, _: u32) -> bool {
    false
}

/// The file if it is a program. Its name can leave out `.exe`.
pub fn program(file: &Path) -> Option<PathBuf> {
    let mut name = file.as_os_str().to_owned();
    if !file.extension().is_some_and(|end| end.eq_ignore_ascii_case("exe")) {
        name.push(".exe");
    }
    Some(PathBuf::from(name)).filter(|file| file.is_file())
}

/// The files of a release that run here: sw8shop builds no others.
pub const TARGET: &str = "windows-x64";

/// A console program that a window starts gets no console window of its own.
pub fn no_window(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW)
}

/// `curl`, `tar`, `icacls`, `ssh-keygen` or `ssh-keyscan` of the system, without a console window.
pub fn system(name: &str) -> Command {
    let mut folder = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    folder.push("System32");
    if name.starts_with("ssh-") {
        folder.push("OpenSSH");
    }
    let mut command = Command::new(folder.join(name).with_extension("exe"));
    no_window(&mut command);
    command
}

/// The short name of this computer.
pub fn hostname() -> io::Result<String> {
    env::var("COMPUTERNAME").map_err(io::Error::other)
}

/// The names under which other computers may find this one, the likeliest first.
pub fn names() -> Vec<String> {
    // Windows announces the first one on the local network. A VPN such as Tailscale knows the second.
    let name = full_name().map(|name| name.to_lowercase());
    name.map_or(vec![], |name| vec![format!("{name}.local"), name])
}

/// The name of this computer for people.
pub fn computer_name() -> String {
    full_name().unwrap_or_default()
}

fn full_name() -> Option<String> {
    let (mut name, mut size) = ([0u16; 256], 256);
    // COMPUTERNAME ends after 15 characters.
    // SAFETY: the buffer is ours, and `size` is its length.
    if unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, name.as_mut_ptr(), &mut size) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&name[..size as usize]))
}

/// Where this user's SSH keys and `known_hosts` are.
pub fn ssh_folder() -> io::Result<PathBuf> {
    let home = env::home_dir().ok_or_else(|| io::Error::other("this user has no home folder"))?;
    Ok(home.join(".ssh"))
}

/// Where the SSH server of this computer finds the keys of this user. All administrators have one file, which
/// only a program with their rights can change.
pub fn authorized_keys() -> io::Result<PathBuf> {
    if token(TokenElevation)? != 0 {
        return Ok(keys_of_administrators()?.join("administrators_authorized_keys"));
    }
    if limited() {
        return Err(io::Error::other(
            "the SSH server of Windows keeps the keys of administrators in a protected file, so run this in a \
             terminal that you opened with \"Run as administrator\"",
        ));
    }
    Ok(ssh_folder()?.join("authorized_keys"))
}

/// The rights that the SSH server asks for, on a new file of keys: only administrators and the system for the
/// one of the administrators. The one of a user has them from its folder.
pub fn seal_keys(file: &Path) -> io::Result<()> {
    if !file.starts_with(keys_of_administrators()?) {
        return Ok(());
    }
    let rights = ["/inheritance:r", "/grant", "*S-1-5-18:F", "*S-1-5-32-544:F"];
    let done = system("icacls").arg(file).args(rights).output()?;
    match done.status.success() {
        true => Ok(()),
        false => Err(io::Error::other(String::from_utf8_lossy(&done.stderr).trim().to_string())),
    }
}

fn keys_of_administrators() -> io::Result<PathBuf> {
    let data = env::var_os("ProgramData").ok_or_else(|| io::Error::other("Windows names no ProgramData"))?;
    Ok(Path::new(&data).join("ssh"))
}

/// One number that Windows knows about the rights of this process.
fn token(what: TOKEN_INFORMATION_CLASS) -> io::Result<i32> {
    let (mut token, mut answer, mut size) = (ptr::null_mut(), 0i32, 0);
    // SAFETY: the handle and the number are ours, and the size is right.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        match GetTokenInformation(token.as_raw_handle(), what, (&raw mut answer).cast(), 4, &mut size) {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(answer),
        }
    }
}

/// From now on Ctrl+C is for the child, which gets it as every program of the terminal does.
pub fn pass_signals_to(_child: u32) -> io::Result<()> {
    unsafe extern "system" fn leave_it(event: u32) -> i32 {
        i32::from(event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT)
    }
    // SAFETY: the function lives as long as the process. A program that starts does not inherit it.
    match unsafe { SetConsoleCtrlHandler(Some(leave_it), 1) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// What a shell gives for this end of a program.
pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// Ends the process at the other end of a socket of this computer. Windows cannot ask a program without a
/// window to end. What a daemon runs is in its jobs, which end with it.
pub fn end_peer(stream: &UnixStream) -> io::Result<()> {
    let (mut pid, mut size) = (0u32, 0);
    // SAFETY: the socket is open, and the answer is one number.
    let asked = unsafe {
        let socket = stream.as_raw_socket() as usize;
        WSAIoctl(
            socket,
            SIO_AF_UNIX_GETPEERPID,
            ptr::null(),
            0,
            (&raw mut pid).cast(),
            4,
            &mut size,
            ptr::null_mut(),
            None,
        )
    };
    if asked != 0 {
        return Err(io::Error::last_os_error());
    }
    end(pid)
}

/// When a process started.
pub fn started(pid: u32) -> io::Result<SystemTime> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    // SAFETY: the handle is open, and the call fills the four times.
    let done =
        unsafe { GetProcessTimes(process.as_raw_handle(), &mut start, &mut end, &mut kernel, &mut user) };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    // Steps of 100 ns since 1601.
    let steps = (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
    let since_1970 = steps.saturating_sub(116_444_736_000_000_000);
    Ok(SystemTime::UNIX_EPOCH + Duration::from_nanos(since_1970 * 100))
}

/// Ends a process of this user.
pub fn end(pid: u32) -> io::Result<()> {
    let process = open(pid, PROCESS_TERMINATE)?;
    // SAFETY: the handle is open.
    match unsafe { TerminateProcess(process.as_raw_handle(), 1) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// This process has more rights than the user's other programs: "Run as administrator". Not so in an SSH
/// session, where every program of an administrator has them.
pub fn raised() -> bool {
    token(TokenElevationType).is_ok_and(|split| split == TokenElevationTypeFull)
}

/// The user is an administrator, and this process has only the rights of a normal user.
pub fn limited() -> bool {
    token(TokenElevationType).is_ok_and(|split| split == TokenElevationTypeLimited)
}

/// With the zero at its end.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Runs this program once more with the rights of an administrator and waits for its end. Windows asks the
/// user first. No argument may have a space.
pub fn run_raised(arguments: &[&str]) -> io::Result<()> {
    let (program, verb) = (wide(env::current_exe()?.as_os_str()), wide("runas".as_ref()));
    let arguments = wide(arguments.join(" ").as_ref());
    // SAFETY: the strings live through the call, and the handle is ours and closed once.
    unsafe {
        let mut run = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            // For a program without a window, Windows only lets its question blink in the taskbar.
            hwnd: GetForegroundWindow(),
            lpVerb: verb.as_ptr(),
            lpFile: program.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        if ShellExecuteExW(&mut run) == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = OwnedHandle::from_raw_handle(run.hProcess);
        let mut code = 1;
        WaitForSingleObject(process.as_raw_handle(), INFINITE);
        GetExitCodeProcess(process.as_raw_handle(), &mut code);
        match code {
            0 => Ok(()),
            _ => Err(io::Error::other(format!("sw8shop ended with {code} as administrator"))),
        }
    }
}

/// Call it before the start of a program that outlives this one. Windows gives every program all handles
/// that can be inherited, so it would hold our output open, and whoever reads that would wait for its end.
pub fn keep_stdio() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain calls. There may be no such handle, and then there is nothing to keep.
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// The program gets no window, none of our output, and leaves the job that we run in, so it can outlive us.
/// Some jobs let nothing out, such as the one of cargo. There the program ends with the job.
pub fn apart(command: &mut Command) -> &mut Command {
    keep_stdio();
    // SAFETY: `limits` is data for which zero is valid. Without a job the call fails, and nothing holds us.
    let held = unsafe {
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
        let size = size_of_val(&limits) as u32;
        let out = (&raw mut limits).cast();
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            out,
            size,
            ptr::null_mut(),
        ) != 0
            && limits.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_BREAKAWAY_OK == 0
    };
    command.creation_flags(CREATE_NO_WINDOW | if held { 0 } else { CREATE_BREAKAWAY_FROM_JOB })
}

/// Windows counts each program as itself.
pub fn count_as_itself() -> io::Result<()> {
    Ok(())
}

/// Runs this program in the place of this process, which only waits and ends as it does. Returns only an
/// error.
pub fn become_program(command: &mut Command) -> io::Error {
    if let Err(e) = pass_signals_to(0) {
        return e;
    }
    match command.status() {
        Ok(status) => process::exit(exit_code(status)),
        Err(e) => e,
    }
}

/// The terminal asks its programs to end, and gives them a moment for it.
pub struct Ending(Receiver<()>);

impl Ending {
    /// From now on this process does not end by itself then, but Windows ends it after 5 seconds. Once in
    /// a process.
    pub fn watch() -> io::Result<Ending> {
        static CLOSED: OnceLock<Sender<()>> = OnceLock::new();
        unsafe extern "system" fn closed(event: u32) -> i32 {
            if event != CTRL_CLOSE_EVENT {
                return 0;
            }
            CLOSED.get().map(|closed| closed.send(()));
            // The process ends when this returns.
            loop {
                thread::park();
            }
        }
        let (sender, closing) = mpsc::channel();
        CLOSED.set(sender).map_err(|_| io::Error::other("the end is watched already"))?;
        // SAFETY: the function lives as long as the process, and runs on a thread of its own.
        match unsafe { SetConsoleCtrlHandler(Some(closed), 1) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(Ending(closing)),
        }
    }

    pub fn wait(self) {
        let _ = self.0.recv();
    }
}

/// The process that started this one.
pub struct Parent(OwnedHandle);

impl Parent {
    pub fn now() -> io::Result<Parent> {
        let us = processes()?.into_iter().find(|p| p.pid == process::id());
        let us = us.ok_or_else(|| io::Error::other("this process is not in the list"))?;
        open(us.ppid, PROCESS_SYNCHRONIZE).map(Parent)
    }

    /// Returns when it has ended.
    pub fn wait(self) {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) };
    }
}

/// tokio has no Unix sockets on Windows, but this type of it drives any connected socket.
#[cfg(feature = "tokio")]
pub type Stream = tokio::net::TcpStream;

/// Its thread waits for the next client also after the drop, until the process ends.
#[cfg(feature = "tokio")]
pub struct Listener(tokio::sync::Mutex<tokio::sync::mpsc::Receiver<io::Result<UnixStream>>>);

/// For the programs of this user only: the socket gets the access list of its folder.
#[cfg(feature = "tokio")]
pub fn listen(path: &Path) -> io::Result<Listener> {
    let listener = UnixListener::bind(path)?;
    let (clients, accepted) = tokio::sync::mpsc::channel(1);
    thread::Builder::new()
        .name("accept".into())
        .spawn(move || while clients.blocking_send(listener.accept().map(|(stream, _)| stream)).is_ok() {})?;
    Ok(Listener(tokio::sync::Mutex::new(accepted)))
}

#[cfg(feature = "tokio")]
impl Listener {
    pub async fn accept(&self) -> io::Result<(Stream, ())> {
        use std::os::windows::io::{FromRawSocket, IntoRawSocket};
        let client = self.0.lock().await.recv().await;
        let client = client.unwrap_or_else(|| Err(io::Error::other("the thread that accepts ended")))?;
        client.set_nonblocking(true)?;
        // SAFETY: `into_raw_socket` gives the socket away, so it has one owner.
        let client = unsafe { std::net::TcpStream::from_raw_socket(client.into_raw_socket()) };
        Ok((Stream::from_std(client)?, ()))
    }
}

/// Never: a program apart from every console gets no request to end. Its own requests end it.
#[cfg(feature = "tokio")]
pub fn asked_to_end() -> io::Result<impl Future<Output = ()>> {
    Ok(std::future::pending())
}

/// Without `\\?\`, which other programs do not read as the same folder: Claude names its folder of a
/// project after the path.
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    let Some(plain) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) else { return Ok(path) };
    Ok(match plain.strip_prefix(r"UNC\") {
        Some(share) => PathBuf::from(format!(r"\\{share}")),
        None => PathBuf::from(plain),
    })
}

/// Windows cannot open a folder to make its names durable, and its file system keeps a rename by itself.
pub fn sync_folder(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// A file of a package that runs.
pub fn runs(_: &Metadata, path: &Path) -> bool {
    path.extension().is_some_and(|end| end.eq_ignore_ascii_case("exe"))
}

/// After the copy of a file of a package: it has the access list of its folder.
pub fn copy_rights(_: &Metadata, _: &Path) -> io::Result<()> {
    Ok(())
}

/// To the Recycle Bin, where the user can put it back.
pub fn trash(path: &Path) -> io::Result<()> {
    let root = path.ancestors().last().unwrap_or(path);
    // SAFETY: the string ends with a zero.
    if unsafe { GetDriveTypeW(wide(root.as_os_str()).as_ptr()) } != DRIVE_FIXED {
        // Windows would delete it at once.
        return Err(io::Error::other("Windows keeps a Recycle Bin only on fixed drives"));
    }
    // A list of one path: it ends with two zeros.
    let mut from = wide(path.as_os_str());
    from.push(0);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NO_UI) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: ptr::null_mut(),
        lpszProgressTitle: ptr::null(),
    };
    // SAFETY: the strings live until it returns.
    match unsafe { SHFileOperationW(&mut operation) } {
        0 if operation.fAnyOperationsAborted == 0 => Ok(()),
        0 => Err(io::Error::other("the move to the Recycle Bin was stopped")),
        code => Err(io::Error::other(format!("Windows error {code:#x}"))),
    }
}

/// For `Group::of`, from a process that runs apart: the program leads a group of its own and gets none of
/// our descriptors.
pub fn apart_in_group(command: &mut Command) -> &mut Command {
    own_group(command)
}

/// Windows starts these programs when the user logs in.
const LOGIN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// What the user chose for each of them under Startup apps.
const LOGIN_CHOICE: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// The value `sw8shop` of a key of the user.
fn login_value(key: &str) -> Option<Vec<u8>> {
    let (key, name) = (wide(key.as_ref()), wide("sw8shop".as_ref()));
    let mut value = vec![0u8; 4096];
    let mut size = value.len() as u32;
    // SAFETY: the strings and the buffer live through the call, and `size` is the buffer's.
    let error = unsafe {
        let (kind, to) = (ptr::null_mut(), value.as_mut_ptr().cast());
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_ANY, kind, to, &mut size)
    };
    value.truncate(size as usize);
    (error == ERROR_SUCCESS).then_some(value)
}

/// If the home folder is the one of the account. With another USERPROFILE, as in a test, the registry is still
/// the one of the account.
fn is_own_home() -> bool {
    let (mut token, mut folder, mut size) = (ptr::null_mut(), [0u16; 1024], 1024);
    // SAFETY: the handle and the buffer are ours, and `size` is the buffer's.
    let found = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        GetUserProfileDirectoryW(token.as_raw_handle(), folder.as_mut_ptr(), &mut size) != 0
    };
    let length = folder.iter().position(|c| *c == 0).unwrap_or(0);
    let folder = OsString::from_wide(&folder[..length]);
    found && env::home_dir().is_some_and(|home| home.as_os_str().eq_ignore_ascii_case(&folder))
}

/// If the system starts sw8shop when the user logs in. `None`: it cannot here.
pub fn at_login() -> Option<bool> {
    // Windows writes an odd first byte when the user turns a program off.
    let off =
        || login_value(LOGIN_CHOICE).and_then(|choice| choice.first().copied()).is_some_and(|b| b & 1 == 1);
    is_own_home().then(|| login_value(LOGIN).is_some() && !off())
}

/// Lets the system start `program` in the background when the user logs in, or nothing. Returns what the
/// system then has: the user can have turned it off there.
pub fn set_at_login(program: Option<&Path>) -> io::Result<bool> {
    if !is_own_home() {
        return if program.is_some() { Err(io::ErrorKind::Unsupported.into()) } else { Ok(false) };
    }
    let (key, name) = (wide(LOGIN.as_ref()), wide("sw8shop".as_ref()));
    let error = if let Some(program) = program {
        // A console program gets a window at the login. This host of Windows gives it a console without one.
        let mut line = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        line.push("\\System32\\conhost.exe --headless \"");
        line.push(program);
        line.push("\" project ls");
        let line: Vec<u8> = wide(&line).into_iter().flat_map(u16::to_ne_bytes).collect();
        if login_value(LOGIN).as_ref() == Some(&line) {
            return Ok(at_login() == Some(true));
        }
        let (value, size) = (line.as_ptr().cast(), line.len() as u32);
        // SAFETY: the strings live through the call, and the size is that of the value with its end.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value, size) }
    } else {
        // SAFETY: the strings live through the call.
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
            error => error,
        }
    };
    match error {
        ERROR_SUCCESS => Ok(at_login() == Some(true)),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}
