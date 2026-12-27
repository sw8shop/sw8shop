//! The user's console on Windows, for `attach`. Keys and new sizes come as input records, so no
//! signal is needed for a new size.

use crate::attach::{Happened, RESET};
use std::{
    fs::File,
    io::{self, Write},
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
    sync::{Mutex, PoisonError, mpsc::Sender},
    thread::{self, JoinHandle},
};
use sw8_protocol::Size;
use windows_sys::{
    Win32::{
        Foundation::{STATUS_CONTROL_C_EXIT, WAIT_OBJECT_0},
        System::{
            Console::{
                CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, DISABLE_NEWLINE_AUTO_RETURN,
                ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
                ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT,
                FlushConsoleInputBuffer, GetConsoleMode, GetConsoleOutputCP, GetConsoleScreenBufferInfo,
                INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, SetConsoleCtrlHandler, SetConsoleMode,
                SetConsoleOutputCP, WINDOW_BUFFER_SIZE_EVENT,
            },
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::BOOL,
};

/// Ctrl+C or Ctrl+Break, as the console reports them.
pub type Signal = u32;

const UTF8: u32 = 65001;

/// The user's console in raw mode. Drop restores it, also after an error or a panic.
pub struct Tty {
    input: File,
    pub output: File,
    /// The modes of input and output, and the code page of the output.
    saved: (u32, u32, u32),
}

fn mode(file: &File) -> Option<u32> {
    let mut mode = 0;
    // SAFETY: the handle is open. The call fails for a handle that is no console.
    (unsafe { GetConsoleMode(file.as_raw_handle(), &mut mode) } != 0).then_some(mode)
}

fn check(ok: BOOL) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Tty {
    pub fn raw() -> io::Result<Tty> {
        let input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
        let output = File::from(io::stdout().as_handle().try_clone_to_owned()?);
        let (Some(input_mode), Some(output_mode)) = (mode(&input), mode(&output)) else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "attach needs a terminal"));
        };
        // SAFETY: a plain call.
        let tty = Tty { input, output, saved: (input_mode, output_mode, unsafe { GetConsoleOutputCP() }) };
        let raw = input_mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT);
        let vt = ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN;
        // SAFETY: the handles are open.
        unsafe {
            check(SetConsoleMode(
                tty.input.as_raw_handle(),
                raw | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT,
            ))?;
            check(SetConsoleMode(tty.output.as_raw_handle(), output_mode | vt))?;
            // The output is UTF-8, as on macOS.
            check(SetConsoleOutputCP(UTF8))?;
        }
        Ok(tty)
    }

    pub fn size(&self) -> Option<Size> {
        // SAFETY: the handle is open and the call fills `info`.
        let window = unsafe {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            (GetConsoleScreenBufferInfo(self.output.as_raw_handle(), &mut info) != 0)
                .then_some(info.srWindow)?
        };
        let cols = u16::try_from(window.Right - window.Left + 1).ok()?;
        let rows = u16::try_from(window.Bottom - window.Top + 1).ok()?;
        (cols > 0 && rows > 0).then_some(Size { cols, rows })
    }

    /// Sends what the user types and new sizes until the result is dropped.
    pub fn read_keys(&self, events: Sender<Happened>) -> io::Result<KeyThread> {
        // SAFETY: a plain call. Once set, the event stays set.
        let end = unsafe { CreateEventW(null(), 1, 0, null()) };
        if end.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and nobody else closes it.
        let end = unsafe { OwnedHandle::from_raw_handle(end) };
        let (ended, input) = (end.try_clone()?, self.input.try_clone()?);
        let thread = thread::Builder::new().name("keyboard".into()).spawn(move || {
            // SAFETY: an input record is plain data.
            let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
            let mut units = vec![];
            loop {
                let handles = [ended.as_raw_handle(), input.as_raw_handle()];
                let mut n = 0;
                // SAFETY: the handles are open and `records` has room for its length. The end wins when
                // both are ready, so nothing is read after it.
                let read = unsafe {
                    WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) == WAIT_OBJECT_0 + 1
                        && ReadConsoleInputW(input.as_raw_handle(), records.as_mut_ptr(), 64, &mut n) != 0
                };
                if !read {
                    let _ = events.send(Happened::NoInput);
                    break;
                }
                let mut resized = false;
                for record in &records[..n as usize] {
                    match u32::from(record.EventType) {
                        KEY_EVENT => {
                            // SAFETY: the type says which field is there.
                            let (key, unit) =
                                unsafe { (record.Event.KeyEvent, record.Event.KeyEvent.uChar.UnicodeChar) };
                            // Keys and the sequences of the terminal come as characters. A key without one,
                            // such as Shift alone, has 0.
                            if key.bKeyDown != 0 && unit != 0 {
                                units.extend(std::iter::repeat_n(unit, key.wRepeatCount.into()));
                            }
                        }
                        WINDOW_BUFFER_SIZE_EVENT => resized = true,
                        _ => {}
                    }
                }
                // A character outside the BMP comes in two records, which can come in two reads.
                let half = units.pop_if(|unit| matches!(*unit, 0xd800..=0xdbff));
                let typed: String = char::decode_utf16(units.drain(..))
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect();
                units.extend(half);
                let sent = (typed.is_empty() || events.send(Happened::Typed(typed.into_bytes())).is_ok())
                    && (!resized || events.send(Happened::Resized).is_ok());
                if !sent {
                    break;
                }
            }
        })?;
        Ok(KeyThread(Some((end, thread))))
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        // The program can have text below its cursor, so the next prompt starts under all of it.
        let _ = self.output.write_all(&[RESET, b"\x1b[999;1H\r\n"].concat());
        let (input_mode, output_mode, code_page) = self.saved;
        // SAFETY: the handles are open.
        unsafe {
            // Late answers of the terminal must not become input of the shell.
            FlushConsoleInputBuffer(self.input.as_raw_handle());
            SetConsoleMode(self.input.as_raw_handle(), input_mode);
            SetConsoleMode(self.output.as_raw_handle(), output_mode);
            SetConsoleOutputCP(code_page);
        }
    }
}

/// Drop ends the thread, without reading more.
pub struct KeyThread(Option<(OwnedHandle, JoinHandle<()>)>);

impl Drop for KeyThread {
    fn drop(&mut self) {
        if let Some((end, thread)) = self.0.take() {
            // SAFETY: the event is open.
            unsafe { SetEvent(end.as_raw_handle()) };
            let _ = thread.join();
        }
    }
}

static EVENTS: Mutex<Option<Sender<Happened>>> = Mutex::new(None);

/// Runs on a thread of its own. In raw mode Ctrl+C is a key for the program, but Ctrl+Break and
/// another process can still send these.
unsafe extern "system" fn on_ctrl(kind: u32) -> BOOL {
    let events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
    let caught = matches!(kind, CTRL_C_EVENT | CTRL_BREAK_EVENT)
        && events.as_ref().is_some_and(|events| events.send(Happened::Stopped(kind)).is_ok());
    // Otherwise the next handler, at the end the one that ends the process. A closed console needs
    // nothing restored.
    caught.into()
}

/// Drop gives Ctrl+C and Ctrl+Break their default action back.
pub struct Signals;

impl Signals {
    pub fn catch(events: Sender<Happened>) -> io::Result<Signals> {
        *EVENTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(events);
        // SAFETY: the handler is a plain function.
        check(unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) })?;
        Ok(Signals)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        // SAFETY: as in `catch`.
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 0) };
        *EVENTS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Ends the process as Ctrl+C or Ctrl+Break does, once the console is restored.
pub fn end_by(_: Signal) -> io::Error {
    std::process::exit(STATUS_CONTROL_C_EXIT)
}
