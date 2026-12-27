//! What only macOS has: its menu, its quit, its folder dialog and its way to open a link.

use crate::Event;
use anyhow::Context;
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{NSResponder, NSWorkspace};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL, ns_string};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAttachment,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse, UNNotificationSound,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, atomic::Ordering},
};
use sw8_client::{Client, SystemNotice};
use sw8_protocol::Home;
use tao::{
    event_loop::{ControlFlow, EventLoopProxy},
    window::{Window, WindowBuilder},
};
use wry::{WebView, WebViewBuilder, WebViewExtMacOS};

/// Before the window. It keeps the menu.
pub fn start(_: &Home, proxy: EventLoopProxy<Event>) -> anyhow::Result<muda::Menu> {
    let menu = menu()?;
    terminate::ask_first(proxy);
    Ok(menu)
}

pub fn decorate(window: WindowBuilder) -> WindowBuilder {
    window
}

define_class!(
    // WebKit sends a key that a page did not use up the responder chain. There tao's view is next, and it
    // gives every key to the text input of macOS, although the page has the keys. That types the key's
    // own character into the page: an arrow at the end of a text types a box (tauri-apps/tauri#10194).
    // So the key ends here.
    #[unsafe(super(NSResponder))]
    struct Unused;

    impl Unused {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, _event: &AnyObject) {}
    }
);

/// A page in the window. `Unused` comes between it and what is above it.
pub fn build(builder: WebViewBuilder<'_>, window: &Window) -> wry::Result<WebView> {
    thread_local!(static UNUSED: Retained<Unused> = {
        let unused = Unused::alloc(MainThreadMarker::new().expect("pages are built on the main thread"));
        // SAFETY: a new NSResponder without state.
        unsafe { msg_send![super(unused.set_ivars(())), init] }
    });
    let view = builder.build_as_child(window)?;
    let page = view.webview();
    UNUSED.with(|unused| {
        // SAFETY: AppKit keeps neither. `unused` lives as long as this thread, and what is above the page
        // is tao's view, which lives as long as its window.
        unsafe {
            let above: Option<Retained<NSResponder>> = msg_send![&*page, nextResponder];
            unused.setNextResponder(above.as_deref());
            let _: () = msg_send![&*page, setNextResponder: &**unused];
        }
    });
    Ok(view)
}

/// Through AppKit, like every other quit, so that it asks first.
pub fn close(_: &mut Client) -> anyhow::Result<()> {
    terminate::later();
    Ok(())
}

pub fn quit(_: &mut ControlFlow) {
    terminate::DONE.store(true, Ordering::SeqCst);
}

/// The folder dialog of macOS. It does not stop the window meanwhile.
pub fn pick(window: &Window, files: bool, chosen: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()> {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSWindow};
    use tao::platform::macos::WindowExtMacOS;
    let panel = NSOpenPanel::openPanel(MainThreadMarker::new().context("not the main thread")?);
    panel.setCanChooseFiles(files);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(files);
    let asked = panel.clone();
    let done = RcBlock::new(move |answer| {
        if answer != NSModalResponseOK {
            return;
        }
        let urls = asked.URLs();
        let paths: Vec<PathBuf> = (0..urls.count())
            .filter_map(|i| urls.objectAtIndex(i).path())
            .map(|p| p.to_string().into())
            .collect();
        if !paths.is_empty() {
            chosen(paths);
        }
    });
    // SAFETY: the window is alive, and this is the main thread.
    let window: &NSWindow = unsafe { &*window.ns_window().cast() };
    panel.beginSheetModalForWindow_completionHandler(window, &done);
    Ok(())
}

pub fn open(url: &str) -> anyhow::Result<()> {
    let mut child = std::process::Command::new("open").arg(url).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The entry of a file that `reveal` shows.
pub const REVEAL: &str = "Show in Finder";

pub fn reveal(path: &Path) -> anyhow::Result<()> {
    let mut child = std::process::Command::new("open").arg("-R").arg(path).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

const VS_CODE: &str = "com.microsoft.VSCode";

pub fn has_vs_code() -> bool {
    NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(VS_CODE))
        .is_some()
}

/// A file opens in the window of its folder if VS Code has one.
pub fn vs_code(path: &Path) -> anyhow::Result<()> {
    let opened = std::process::Command::new("open").args(["-b", VS_CODE]).arg(path).output()?;
    anyhow::ensure!(opened.status.success(), "{}", String::from_utf8_lossy(&opened.stderr).trim());
    Ok(())
}

define_class!(
    /// Gets the clicks on notices, and shows them also while the window is in front.
    #[unsafe(super(NSObject))]
    #[ivars = Mutex<EventLoopProxy<Event>>]
    struct Clicks;

    unsafe impl NSObjectProtocol for Clicks {}

    unsafe impl UNUserNotificationCenterDelegate for Clicks {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            _: &UNUserNotificationCenter,
            _: &UNNotification,
            done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let all = UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound;
            done.call((all,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn clicked(
            &self,
            _: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            let id = response.notification().request().identifier().to_string();
            // One of an earlier run only brings the window to the front.
            let id = id.strip_prefix(&run()).and_then(|id| id.parse().ok());
            let proxy = self.ivars().lock().unwrap();
            let _ = proxy.send_event(Event::WithWindow(Box::new(|window| {
                window.set_minimized(false);
                window.set_focus();
            })));
            if let Some(id) = id {
                let _ = proxy.send_event(sw8_client::Event::NoticeOpened(id).into());
            }
            done.call(());
        }
    }
);

/// Before the number of a notice: the numbers begin again in each run.
fn run() -> String {
    format!("{}-", std::process::id())
}

/// `None`: macOS gives a program outside an app no notices, and its call would end the process.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    NSBundle::mainBundle().bundleIdentifier()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

/// macOS asks the user once, and answers by itself from then on.
pub fn allow_notices(proxy: &EventLoopProxy<Event>) {
    let answer = proxy.clone();
    let Some(center) = center() else {
        let _ = answer.send_event(sw8_client::Event::NoticesAllowed(false).into());
        return;
    };
    static CLICKS: OnceLock<Retained<Clicks>> = OnceLock::new();
    let clicks = CLICKS.get_or_init(|| {
        let clicks = Clicks::alloc().set_ivars(Mutex::new(proxy.clone()));
        // SAFETY: a new NSObject.
        unsafe { msg_send![super(clicks), init] }
    });
    center.setDelegate(Some(ProtocolObject::from_ref(&**clicks)));
    let answered = RcBlock::new(move |allowed: Bool, error: *mut NSError| {
        // SAFETY: macOS gives an error or null.
        if let Some(error) = unsafe { error.as_ref() } {
            eprintln!("notifications: {}", error.localizedDescription());
        }
        let _ = answer.send_event(sw8_client::Event::NoticesAllowed(allowed.as_bool()).into());
    });
    let wants = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
    center.requestAuthorizationWithOptions_completionHandler(wants, &answered);
}

pub fn notify(_: &EventLoopProxy<Event>, _: &Window, notice: SystemNotice) -> anyhow::Result<()> {
    let center = center().context("macOS shows notifications only of an app")?;
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notice.title));
    content.setBody(&NSString::from_str(&notice.text));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    if let Some(image) = &notice.image {
        let file = NSURL::fileURLWithPath(&NSString::from_str(&image.to_string_lossy()));
        // SAFETY: no options.
        let picture = unsafe {
            UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(ns_string!(""), &file, None)
        };
        // A picture that macOS does not take is no reason to lose the text.
        if let Ok(picture) = picture {
            content.setAttachments(&NSArray::from_retained_slice(&[picture]));
        }
    }
    let id = NSString::from_str(&format!("{}{}", run(), notice.id));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    center.addNotificationRequest_withCompletionHandler(&request, None);
    Ok(())
}

fn menu() -> anyhow::Result<muda::Menu> {
    use muda::{Menu, PredefinedMenuItem as Item, Submenu};
    let app = Submenu::with_items("sw8shop", true, &[&Item::hide(None), &Item::quit(None)])?;
    let edit = Submenu::with_items(
        "Edit",
        true,
        &[
            &Item::undo(None),
            &Item::redo(None),
            &Item::separator(),
            &Item::cut(None),
            &Item::copy(None),
            &Item::paste(None),
            &Item::select_all(None),
        ],
    )?;
    let menu = Menu::with_items(&[&app, &edit])?;
    menu.init_for_nsapp();
    Ok(menu)
}

/// AppKit asks the app before every quit. tao's delegate does not answer, so the app adds the answer
/// to its class: it lets the pages that the user leaves run their last actions first.
mod terminate {
    use crate::Event;
    use objc2::{
        ffi, msg_send,
        runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
        sel,
    };
    use objc2_foundation::NSString;
    use std::{
        ptr,
        sync::{
            Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use sw8_client as client;
    use tao::event_loop::EventLoopProxy;

    static PROXY: OnceLock<Mutex<EventLoopProxy<Event>>> = OnceLock::new();
    /// The pages that the user left have run their last actions, or their time is over.
    pub static DONE: AtomicBool = AtomicBool::new(false);
    const NOW: usize = 1; // NSTerminateNow
    type Answer = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;

    /// After the event loop exists, which sets tao's delegate.
    pub fn ask_first(proxy: EventLoopProxy<Event>) {
        let _ = PROXY.set(Mutex::new(proxy));
        // SAFETY: on the main thread, before the loop runs. The method has the types it names.
        unsafe {
            let app: *mut AnyObject = msg_send![AnyClass::get(c"NSApplication").unwrap(), sharedApplication];
            let delegate: *mut AnyObject = msg_send![app, delegate];
            if delegate.is_null() {
                return;
            }
            let class = ffi::object_getClass(delegate).cast_mut();
            let answer: Answer = should_terminate;
            ffi::class_addMethod(
                class,
                sel!(applicationShouldTerminate:),
                std::mem::transmute::<Answer, Imp>(answer),
                c"Q@:@".as_ptr(),
            );
            // AppKit learns what a delegate answers when it gets the delegate.
            let _: () = msg_send![app, setDelegate: delegate];
        }
    }

    /// Out of the event handler, which AppKit's question enters again.
    pub fn later() {
        // SAFETY: on the main thread.
        unsafe {
            let app: *mut AnyObject = msg_send![AnyClass::get(c"NSApplication").unwrap(), sharedApplication];
            let none: *mut AnyObject = ptr::null_mut();
            let _: () =
                msg_send![app, performSelector: sel!(terminate:), withObject: none, afterDelay: 0.0f64];
        }
    }

    /// Runs the loop until the last actions are done, at most 16 s, then lets AppKit quit.
    unsafe extern "C-unwind" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        if let Some(proxy) = PROXY.get() {
            let _ = proxy.lock().unwrap().send_event(client::Event::Quit.into());
        }
        let until = Instant::now() + Duration::from_secs(16);
        let mode = NSString::from_str("kCFRunLoopDefaultMode");
        while !DONE.load(Ordering::SeqCst) && Instant::now() < until {
            // SAFETY: on the main thread, as AppKit asks there.
            unsafe {
                let run_loop: *mut AnyObject =
                    msg_send![AnyClass::get(c"NSRunLoop").unwrap(), currentRunLoop];
                let date: *mut AnyObject =
                    msg_send![AnyClass::get(c"NSDate").unwrap(), dateWithTimeIntervalSinceNow: 0.1f64];
                let _: Bool = msg_send![run_loop, runMode: &*mode, beforeDate: date];
            }
        }
        NOW
    }
}
