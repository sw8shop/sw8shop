//! One console of Windows (ConPTY) and the program in it. `pty.rs` has the same names for macOS.
//!
//! The console is Microsoft's `conpty.dll` with `OpenConsole.exe`, which ship with sw8shop. The one
//! of Windows draws the program's output again and loses parts of it, such as the status that a program
//! reports with OSC 7501.

use crate::terminal::Spawn;
use std::{
    env,
    ffi::{OsStr, c_void},
    fs::File,
    io, iter, mem,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr,
};
use sw8_platform::Group;
use sw8_protocol::{Exit, Size};
use windows_sys::{
    Win32::{
        Foundation::{FARPROC, HANDLE, WAIT_OBJECT_0},
        System::{
            Console::{COORD, HPCON, SetConsoleCtrlHandler},
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
                InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
                STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    },
    core::{HRESULT, PCSTR},
};

pub struct Pty {
    /// Windows does not reuse it while `process` is open.
    pub pid: i32,
    process: OwnedHandle,
    /// `None` once the programs were asked to end.
    console: Option<Console>,
    input: File,
    output: File,
    /// The drop ends what the program left in it. On macOS that lives on without the terminal.
    job: Group,
}

impl Pty {
    pub fn spawn(spec: &Spawn, size: Size) -> io::Result<Pty> {
        let program = wide(find(spec)?)?;
        let mut line = String::new();
        for arg in &spec.argv {
            quote(&mut line, arg);
        }
        let mut line = wide(line)?;
        let mut env = vec![];
        for (name, value) in &spec.env {
            env.extend(wide(format!("{name}={value}"))?);
        }
        // An empty block has two zeros as well.
        env.extend([0, 0]);
        let cwd = wide(&spec.cwd)?;

        let (theirs_in, input) = io::pipe()?;
        let (output, theirs_out) = io::pipe()?;
        let console = Console::new(size, theirs_in.as_raw_handle(), theirs_out.as_raw_handle())?;
        let job = Group::empty()?;

        let jobs: [HANDLE; 1] = [job.as_raw_handle()];
        let attributes = Attributes::new(console.handle, &jobs)?;
        // SAFETY: zero is valid for both, all text ends with a zero, and everything that the
        // pointers show lives until the end of the block.
        let (process, pid) = unsafe {
            // A daemon that ignores Ctrl-C would give that to the program.
            SetConsoleCtrlHandler(None, 0);
            let mut start: STARTUPINFOEXW = mem::zeroed();
            start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // With no handles here it uses the console, and not the daemon's own output.
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            start.lpAttributeList = attributes.0.as_ptr().cast_mut().cast();
            let mut started: PROCESS_INFORMATION = mem::zeroed();
            let ok = CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env.as_ptr().cast(),
                cwd.as_ptr(),
                &raw const start.StartupInfo,
                &mut started,
            );
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            drop(OwnedHandle::from_raw_handle(started.hThread));
            (OwnedHandle::from_raw_handle(started.hProcess), started.dwProcessId as i32)
        };
        // From now on the console ends with its last program, and then `output` ends.
        // SAFETY: the console is open.
        check(unsafe { (console.calls.release)(console.handle) })?;
        Ok(Pty {
            pid,
            process,
            console: Some(console),
            input: OwnedHandle::from(input).into(),
            output: OwnedHandle::from(output).into(),
            job,
        })
    }

    pub fn reader(&self) -> io::Result<File> {
        self.output.try_clone()
    }

    pub fn writer(&self) -> io::Result<File> {
        self.input.try_clone()
    }

    pub fn waiter(&self) -> io::Result<Waiter> {
        self.process.try_clone().map(Waiter)
    }

    pub fn resize(&self, size: Size) -> io::Result<()> {
        // SAFETY: the console is open.
        self.console.as_ref().map_or(Ok(()), |c| check(unsafe { (c.calls.resize)(c.handle, coord(size)) }))
    }

    /// The pids of the terminal's processes that still live.
    pub fn alive(&mut self) -> Vec<i32> {
        self.job.alive()
    }

    /// Asks all programs in the console to end, as a closed terminal window does. Their output ends
    /// here, so nobody sees their last words.
    pub fn soften(&mut self) {
        self.console = None;
    }

    /// Ends all processes of the terminal.
    pub fn kill(&mut self) {
        self.job.kill();
    }
}

/// Waits for the program of a `Pty` on another thread.
pub struct Waiter(OwnedHandle);

impl Waiter {
    /// Blocks until the program ends.
    pub fn wait(&self) -> io::Result<Exit> {
        let mut code = 0;
        // SAFETY: the handle is open.
        unsafe {
            if WaitForSingleObject(self.0.as_raw_handle(), INFINITE) != WAIT_OBJECT_0
                || GetExitCodeProcess(self.0.as_raw_handle(), &mut code) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Exit { code: Some(code as i32), signal: None })
    }

    pub fn reap(self) {}
}

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type Release = unsafe extern "system" fn(HPCON) -> HRESULT;
type Close = unsafe extern "system" fn(HPCON);

struct Calls {
    create: Create,
    resize: Resize,
    release: Release,
    close: Close,
}

impl Calls {
    fn load() -> io::Result<Calls> {
        // `scripts/setup.ps1` puts it there, and the installer puts it beside the program.
        let dll = if cfg!(debug_assertions) {
            PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\.tools\conpty\conpty.dll"))
        } else {
            env::current_exe()?.canonicalize()?.with_file_name("conpty.dll")
        };
        // SAFETY: the library is our own and stays loaded, and these are the types of its functions.
        unsafe {
            let library = LoadLibraryW(wide(&dll)?.as_ptr());
            if library.is_null() {
                let e = io::Error::last_os_error();
                return Err(io::Error::new(e.kind(), format!("{}: {e}", dll.display())));
            }
            let call = |name: PCSTR| -> io::Result<FARPROC> {
                let call = GetProcAddress(library, name);
                if call.is_none() { Err(io::Error::last_os_error()) } else { Ok(call) }
            };
            Ok(Calls {
                create: mem::transmute::<FARPROC, Create>(call(
                    c"ConptyCreatePseudoConsole".as_ptr().cast(),
                )?),
                resize: mem::transmute::<FARPROC, Resize>(call(
                    c"ConptyResizePseudoConsole".as_ptr().cast(),
                )?),
                release: mem::transmute::<FARPROC, Release>(call(
                    c"ConptyReleasePseudoConsole".as_ptr().cast(),
                )?),
                close: mem::transmute::<FARPROC, Close>(call(c"ConptyClosePseudoConsole".as_ptr().cast())?),
            })
        }
    }
}

struct Console {
    calls: Calls,
    handle: HPCON,
}

impl Console {
    /// Makes its own copies of the two ends.
    fn new(size: Size, input: HANDLE, output: HANDLE) -> io::Result<Console> {
        let calls = Calls::load()?;
        let mut handle = 0;
        // SAFETY: the handles are open.
        check(unsafe { (calls.create)(coord(size), input, output, 0, &mut handle) })?;
        Ok(Console { calls, handle })
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: nothing uses the handle after this.
        unsafe { (self.calls.close)(self.handle) };
    }
}

/// What the new process gets beside the usual: its console and its job.
struct Attributes(Vec<usize>);

impl Attributes {
    /// `jobs` must live until the process has started.
    fn new(console: HPCON, jobs: &[HANDLE; 1]) -> io::Result<Attributes> {
        let mut size = 0;
        // SAFETY: the first call only tells the size, which the list then has.
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size);
            let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
            let at = list.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(at, 2, 0, &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            let list = Attributes(list);
            let console = (PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, console as *const c_void, size_of::<HPCON>());
            let jobs = (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_ptr().cast(), size_of_val(jobs));
            for (name, value, size) in [console, jobs] {
                let (none, no_size) = (ptr::null_mut(), ptr::null());
                if UpdateProcThreadAttribute(at, 0, name as usize, value, size, none, no_size) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(list)
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list is complete, or `new` had no more than that of it.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn coord(size: Size) -> COORD {
    COORD { X: size.cols as i16, Y: size.rows as i16 }
}

fn check(result: HRESULT) -> io::Result<()> {
    if result < 0 { Err(io::Error::from_raw_os_error(result)) } else { Ok(()) }
}

/// For a call that reads up to the first zero.
fn wide(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let text: Vec<u16> = text.as_ref().encode_wide().collect();
    if text.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a zero character inside the text"));
    }
    Ok(text.into_iter().chain(iter::once(0)).collect())
}

/// The program's file. Windows itself would look in the daemon's folders and not in the PATH of `spec`.
// Only programs, so the `.cmd` files of npm are not found. Windows gives their arguments to
// cmd.exe, which reads them as commands, so they need their own quoting.
fn find(spec: &Spawn) -> io::Result<PathBuf> {
    let name = &spec.argv[0];
    let path = spec.env.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let mut folders: Vec<PathBuf> = env::split_paths(path.map_or("", |(_, path)| path)).collect();
    if name.contains(['/', '\\']) {
        folders = vec![spec.cwd.clone()];
    }
    let file = folders.iter().find_map(|folder| sw8_platform::program(&folder.join(name)));
    file.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{name} is not there")))
}

/// Adds an argument so that the C runtime of the program reads the same text back.
fn quote(line: &mut String, arg: &str) {
    if !line.is_empty() {
        line.push(' ');
    }
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return line.push_str(arg);
    }
    line.push('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            // The ones before a quote count double, and one more makes it a plain character.
            '"' => {
                line.extend(iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        line.push(c);
    }
    line.extend(iter::repeat_n('\\', slashes));
    line.push('"');
}

#[cfg(test)]
mod tests {
    /// What `CommandLineToArgvW` and the C runtime read back as the same arguments.
    #[test]
    fn arguments_are_quoted_for_the_program() {
        for (args, line) in [
            (&["a", "b c", ""][..], r#"a "b c" """#),
            (&[r"C:\dir\", r"C:\my dir\"], r#"C:\dir\ "C:\my dir\\""#),
            (&[r#"say "hi""#, r#"\""#], r#""say \"hi\"" "\\\"""#),
            (&["two\nlines & more"], "\"two\nlines & more\""),
        ] {
            let mut text = String::new();
            args.iter().for_each(|arg| super::quote(&mut text, arg));
            assert_eq!(text, line);
        }
    }
}
