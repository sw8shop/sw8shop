//! What only Windows has: one window for each home, its icon, its quit, its folder dialog, its notifications
//! and its way to open a link.

use crate::Event;
use anyhow::Context;
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};
use sw8_client::{self as client, Client, SystemNotice};
use sw8_protocol::Home;
use tao::{
    event_loop::{ControlFlow, EventLoopProxy},
    platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows},
    window::{Icon, Window, WindowBuilder},
};
use windows::{
    Data::Xml::Dom::{XmlDocument, XmlElement},
    Foundation::TypedEventHandler,
    UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier},
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree,
            },
            Registry::{
                HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
            },
            Threading::CreateMutexW,
        },
        UI::{
            Shell::{
                FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
                ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW,
            },
            WindowsAndMessaging::{
                FindWindowW, IsIconic, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
            },
        },
    },
    core::{HSTRING, PCWSTR, h, w},
};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtWindows};

/// The class of the window, by which a second start finds the first.
const CLASS: &str = "sw8shop";

/// Before the window. A second start for the same home shows the first window and ends. The first keeps the
/// mutex that says so.
pub fn start(home: &Home, _: EventLoopProxy<Event>) -> anyhow::Result<HANDLE> {
    // The name may have no `\` after its namespace.
    let name =
        HSTRING::from(format!(r"Local\sw8shop-window-{}", home.0.display().to_string().replace('\\', "/")));
    // SAFETY: plain calls. The mutex stays until the process ends.
    unsafe {
        let mutex = CreateMutexW(None, false, &name)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // By class, so a window of another home can come up instead.
            if let Ok(first) = FindWindowW(&HSTRING::from(CLASS), PCWSTR::null()) {
                let _ = ShowWindow(first, SW_RESTORE);
                let _ = SetForegroundWindow(first);
            }
            std::process::exit(0);
        }
        Ok(mutex)
    }
}

pub fn decorate(window: WindowBuilder) -> WindowBuilder {
    // The first icon of the executable, see build.rs.
    let icon = || Icon::from_resource(1, None).ok();
    window.with_window_classname(CLASS).with_window_icon(icon()).with_taskbar_icon(icon())
}

/// A page in the window. No reload, find or print of the WebView itself. Copy and paste stay.
pub fn build(builder: WebViewBuilder<'_>, window: &Window) -> wry::Result<WebView> {
    builder.with_browser_accelerator_keys(false).build_as_child(window)
}

pub fn close(client: &mut Client) -> anyhow::Result<()> {
    client.handle(client::Event::Quit)
}

pub fn quit(flow: &mut ControlFlow) {
    // A click on one could reach nobody any more. On a thread of its own, because on this one the event loop
    // would then never end.
    let shown = std::mem::take(&mut *SHOWN.lock().unwrap());
    if !shown.is_empty() {
        let hide =
            move || notifier().map(|notifier| shown.iter().for_each(|toast| drop(notifier.Hide(toast))));
        let _ = std::thread::spawn(hide).join();
    }
    *flow = ControlFlow::Exit;
}

/// The folder dialog of Windows, on a thread of its own so that the window still draws. It picks folders,
/// or with `files` files: Windows has no dialog for both.
pub fn pick(window: &Window, files: bool, chosen: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()> {
    let owner = window.hwnd();
    std::thread::spawn(move || match dialog(owner, files) {
        Ok(paths) if !paths.is_empty() => chosen(paths),
        Ok(_) => {}
        Err(e) => eprintln!("sw8-app: folder dialog: {e}"),
    });
    Ok(())
}

fn dialog(owner: isize, files: bool) -> windows::core::Result<Vec<PathBuf>> {
    // SAFETY: COM on this thread, and each path that it gives is freed once, after the copy.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let only = if files { FOS_ALLOWMULTISELECT } else { FOS_PICKFOLDERS };
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | only)?;
        // Also a cancel.
        if dialog.Show(Some(HWND(owner as _))).is_err() {
            return Ok(vec![]);
        }
        let items = dialog.GetResults()?;
        (0..items.GetCount()?)
            .map(|i| {
                let text = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = OsString::from_wide(text.as_wide());
                CoTaskMemFree(Some(text.0 as _));
                Ok(path.into())
            })
            .collect()
    }
}

pub fn open(url: &str) -> anyhow::Result<()> {
    // SAFETY: a plain call. The strings live through it.
    let done = unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    // It says so with a value above 32.
    anyhow::ensure!(done.0 as isize > 32, "Windows cannot open {url}");
    Ok(())
}

/// The entry of a file that `reveal` shows.
pub const REVEAL: &str = "Show in Explorer";

/// On a thread of its own, because Explorer can need a moment to start.
pub fn reveal(path: &Path) -> anyhow::Result<()> {
    // The shell takes no `/` in a path.
    let path = std::path::absolute(path)?;
    std::thread::spawn(move || {
        if let Err(e) = select(&path) {
            eprintln!("sw8-app: cannot show {}: {e}", path.display());
        }
    });
    Ok(())
}

fn select(path: &Path) -> anyhow::Result<()> {
    // SAFETY: COM on this thread, and the item is freed once, after the call.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let item = ILCreateFromPathW(&HSTRING::from(path));
        anyhow::ensure!(!item.is_null(), "it is not there");
        let done = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        Ok(done?)
    }
}

/// The program of VS Code, from the entry that its installer makes for "Open with".
fn vs_code_program() -> Option<PathBuf> {
    let key = w!(r"Applications\Code.exe\shell\open\command");
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: Windows writes at most `size` bytes, with a zero at the end.
    unsafe {
        let text = Some(text.as_mut_ptr().cast());
        RegGetValueW(HKEY_CLASSES_ROOT, key, PCWSTR::null(), RRF_RT_REG_SZ, None, text, Some(&mut size))
    }
    .ok()
    .ok()?;
    // "C:\...\Code.exe" "%1"
    let line = String::from_utf16_lossy(&text);
    let program = PathBuf::from(line.split('"').nth(1)?);
    program.is_file().then_some(program)
}

pub fn has_vs_code() -> bool {
    vs_code_program().is_some()
}

/// A file opens in the window of its folder if VS Code has one.
pub fn vs_code(path: &Path) -> anyhow::Result<()> {
    let program = vs_code_program().context("it is not installed any more")?;
    let path = std::path::absolute(path)?;
    Command::new(program)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// The name under which Windows keeps the notifications of sw8shop and the user's settings for them.
/// packaging/uninstall.ps1 removes its key.
const APP: &HSTRING = h!("sw8shop");

/// Windows reports a click only while its notification lives.
static SHOWN: Mutex<Vec<ToastNotification>> = Mutex::new(vec![]);

fn notifier() -> windows::core::Result<ToastNotifier> {
    ToastNotificationManager::CreateToastNotifierWithId(APP)
}

/// Windows asks the user nothing. Its settings can turn them off.
pub fn allow_notices(proxy: &EventLoopProxy<Event>) {
    if let Err(e) = register() {
        eprintln!("sw8-app: notifications: {e}");
    }
    // Before the first notification, Windows can have no setting for sw8shop.
    let setting = notifier().and_then(|notifier| notifier.Setting());
    let off = setting.is_ok_and(|setting| setting != NotificationSetting::Enabled);
    let _ = proxy.send_event(client::Event::NoticesAllowed(!off).into());
}

/// The name and the icon of the notifications. The window does it at each start, because an update runs no
/// installer.
fn register() -> anyhow::Result<()> {
    let icon = std::env::temp_dir().join("sw8shop.ico");
    std::fs::write(&icon, include_bytes!("../icon.ico"))?;
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP}"));
    for (name, value) in [(w!("DisplayName"), APP), (w!("IconUri"), &HSTRING::from(icon.as_path()))] {
        // With the zero at its end.
        let size = (value.len() as u32 + 1) * 2;
        // SAFETY: a plain call. The strings live through it.
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, &key, name, REG_SZ.0, Some(value.as_ptr().cast()), size)
        }
        .ok()?;
    }
    Ok(())
}

pub fn notify(proxy: &EventLoopProxy<Event>, window: &Window, notice: SystemNotice) -> anyhow::Result<()> {
    let page = XmlDocument::new()?;
    page.LoadXml(h!(
        r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual></toast>"#
    ))?;
    let texts = page.GetElementsByTagName(h!("text"))?;
    for (at, text) in [(0, &notice.title), (1, &notice.text)] {
        // XML has no other control characters, and Windows refuses the notification with one.
        let text = text.replace(|c: char| c.is_control() && c != '\n', " ");
        texts.Item(at)?.SetInnerText(&HSTRING::from(text))?;
    }
    if let Some(file) = &notice.image {
        let image: XmlElement = page.CreateElement(h!("image"))?;
        image.SetAttribute(h!("src"), &HSTRING::from(file.as_path()))?;
        page.GetElementsByTagName(h!("binding"))?.Item(0)?.AppendChild(&image)?;
    }
    let toast = ToastNotification::CreateToastNotification(&page)?;
    let (proxy, window) = (proxy.clone(), window.hwnd());
    toast.Activated(&TypedEventHandler::new(move |_, _| {
        let window = HWND(window as _);
        // SAFETY: plain calls, which refuse a window that is gone. A window that is not minimized keeps its
        // size.
        unsafe {
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            let _ = SetForegroundWindow(window);
        }
        let _ = proxy.send_event(client::Event::NoticeOpened(notice.id).into());
        Ok(())
    }))?;
    notifier()?.Show(&toast)?;
    SHOWN.lock().unwrap().push(toast);
    Ok(())
}
