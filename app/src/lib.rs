//! The desktop window: the page of `sw8-client` and its panels in WebViews.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as system;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as system;

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::{Mutex, OnceLock},
};
use sw8_client::{
    self as client, Area, Client, Done, PANEL_POLICY, PanelId, Platform, Proxy, Quitting, Ssh, Surface,
};
use sw8_protocol::Home;
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event as TaoEvent, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{Window, WindowBuilder},
};
use wry::{
    DragDropEvent, NewWindowResponse, PermissionKind, PermissionResponse, Rect, WebContext, WebView,
    WebViewBuilder, http::Response,
};

pub enum Event {
    Client(Box<client::Event>),
    /// Gives the window to the test in `tests/flow.rs`.
    WithWindow(Box<dyn FnOnce(&Window) + Send>),
}

impl From<client::Event> for Event {
    fn from(event: client::Event) -> Event {
        Event::Client(Box::new(event))
    }
}

/// `SW8SHOP_BIN`, the one next to this executable in the bundle, or the one of the PATH.
pub fn cli() -> PathBuf {
    if let Some(bin) = std::env::var_os("SW8SHOP_BIN") {
        return bin.into();
    }
    let name = format!("sw8shop{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(name)));
    beside.filter(|cli| cli.is_file()).unwrap_or_else(|| "sw8shop".into())
}

/// Opens the window and never returns. `started` gets the way into the event loop.
pub fn run(home: Home, cli: PathBuf, started: impl FnOnce(EventLoopProxy<Event>)) -> anyhow::Result<()> {
    let event_loop = EventLoopBuilder::<Event>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let _keep = system::start(&home, proxy.clone())?;
    let window = system::decorate(WindowBuilder::new())
        .with_title("sw8shop")
        .with_inner_size(LogicalSize::new(1080.0, 640.0))
        .with_min_inner_size(LogicalSize::new(860.0, 400.0))
        .build(&event_loop)?;
    // Not beside the executable, where Windows may let it write nothing.
    let mut context = WebContext::new(Some(home.0.join("webview")));
    let page = local_only(WebViewBuilder::new_with_web_context(&mut context))
        // Of an address of its own, because only such a page can use the microphone.
        .with_custom_protocol("sw8".into(), |_, _| {
            let page = Response::builder().header("Content-Type", "text/html; charset=utf-8");
            page.body(client::page().into_bytes().into()).unwrap()
        })
        .with_url("sw8://host/")
        // No panel has this handler.
        .with_permission_handler(|kind| match kind {
            PermissionKind::Microphone => PermissionResponse::Allow,
            _ => PermissionResponse::Deny,
        })
        .with_ipc_handler({
            let proxy = proxy.clone();
            move |message| match serde_json::from_str(message.body()) {
                Ok(command) => drop(proxy.send_event(client::Event::Host(command).into())),
                Err(e) => eprintln!("host page: {e}"),
            }
        })
        // The page gets no paths of dropped files, so they come here.
        .with_drag_drop_handler({
            let proxy = proxy.clone();
            move |event| {
                let event = match event {
                    DragDropEvent::Enter { .. } => client::Event::Dragging(true),
                    DragDropEvent::Drop { paths, .. } => client::Event::Dropped(paths),
                    DragDropEvent::Leave => client::Event::Dragging(false),
                    _ => return true,
                };
                let _ = proxy.send_event(event.into());
                true
            }
        })
        .with_bounds(whole(&window));
    // WebView2 has no own schemes, and gives `https://sw8.host/` instead.
    #[cfg(windows)]
    let page = wry::WebViewBuilderExtWindows::with_https_scheme(page, true);
    let host = system::build(page, &window)?;
    started(proxy.clone());
    let context = RefCell::new(context);
    let views =
        Views(Rc::new(Inner { window, host, panels: RefCell::default(), context, proxy: proxy.clone() }));
    let proxy = Mutex::new(proxy);
    let into_loop = Proxy::new(move |event| proxy.lock().unwrap().send_event(event.into()).is_ok());
    let surface = Box::new(views.clone());
    let mut client = Client::new(Platform {
        home,
        cli: Some(cli),
        adds_computers: false,
        key: None,
        surface,
        dial: Box::new(Ssh),
        proxy: into_loop,
    });
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let done = match event {
            TaoEvent::UserEvent(Event::Client(event)) => client.handle(*event),
            TaoEvent::UserEvent(Event::WithWindow(work)) => {
                work(&views.0.window);
                Ok(())
            }
            TaoEvent::WindowEvent { event: WindowEvent::CloseRequested, .. } => system::close(&mut client),
            // The process ends without dropping `client`. This ends the SSH connections.
            TaoEvent::LoopDestroyed => {
                client.end();
                Ok(())
            }
            TaoEvent::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                views.0.host.set_bounds(whole(&views.0.window)).map_err(Into::into)
            }
            TaoEvent::WindowEvent { event: WindowEvent::Focused(has), .. } => {
                client.focus(has);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = done {
            eprintln!("sw8-app: {e:#}");
        }
        match client.quitting() {
            Quitting::No => {}
            Quitting::Until(until) => *flow = ControlFlow::WaitUntil(until),
            Quitting::Done => system::quit(flow),
        }
    })
}

/// The window, its host page and the page of each panel.
#[derive(Clone)]
struct Views(Rc<Inner>);

struct Inner {
    window: Window,
    host: WebView,
    panels: RefCell<BTreeMap<PanelId, WebView>>,
    /// Of every view: WebView2 takes one place for its data in each process.
    context: RefCell<WebContext>,
    proxy: EventLoopProxy<Event>,
}

impl Surface for Views {
    fn host(&self, script: &str, done: Option<Done>) -> anyhow::Result<()> {
        run_in(&self.0.host, script, done)
    }

    fn panel_open(&self, id: PanelId, source: Vec<u8>, area: Option<Area>) -> anyhow::Result<()> {
        let (proxy, parts) = (self.0.proxy.clone(), self.0.proxy.clone());
        let mut context = self.0.context.borrow_mut();
        let page = local_only(WebViewBuilder::new_with_web_context(&mut context))
            .with_asynchronous_custom_protocol("addon".into(), move |_, request, responder| {
                let path = request.uri().path();
                // A part of a file comes from the project's daemon, so the client answers later.
                if path.starts_with("/part/") {
                    let range = request.headers().get("Range").and_then(|range| range.to_str().ok());
                    let done = Box::new(move |part: client::Part| {
                        let answer = Response::builder().status(part.status);
                        let answer = part
                            .headers
                            .into_iter()
                            .fold(answer, |answer, (name, value)| answer.header(name, value));
                        responder.respond(answer.body(part.body).unwrap());
                    });
                    let asked = client::Event::PanelPart {
                        panel: id,
                        path: path.into(),
                        range: range.map(Into::into),
                        done,
                    };
                    let _ = parts.send_event(asked.into());
                    return;
                }
                let Some((kind, body)) = client::panel_file(path, &source) else {
                    return responder.respond(Response::builder().status(404).body(Cow::default()).unwrap());
                };
                let page = Response::builder()
                    .header("Content-Type", format!("{kind}; charset=utf-8"))
                    .header("Content-Security-Policy", PANEL_POLICY);
                responder.respond(page.body(body.to_vec()).unwrap());
            })
            .with_url("addon://panel/")
            // Addons share no cookies or storage, with each other or between two projects.
            .with_incognito(true)
            .with_ipc_handler(move |message| {
                let message = client::Event::PanelMessage { panel: id, body: message.into_body() };
                let _ = proxy.send_event(message.into());
            })
            .with_bounds(bounds(area))
            .with_visible(area.is_some());
        let view = system::build(page, &self.0.window)?;
        self.0.panels.borrow_mut().insert(id, view);
        Ok(())
    }

    fn panel_script(&self, id: PanelId, script: &str, done: Option<Done>) -> anyhow::Result<()> {
        match self.0.panels.borrow().get(&id) {
            Some(view) => run_in(view, script, done),
            None => Ok(()),
        }
    }

    fn panel_place(&self, id: PanelId, area: Option<Area>) -> anyhow::Result<()> {
        if let Some(view) = self.0.panels.borrow().get(&id) {
            view.set_visible(area.is_some())?;
            view.set_bounds(bounds(area))?;
        }
        Ok(())
    }

    fn panel_focus(&self, id: PanelId) {
        if let Some(view) = self.0.panels.borrow().get(&id) {
            let _ = view.focus();
        }
    }

    fn panel_close(&self, id: PanelId) {
        self.0.panels.borrow_mut().remove(&id);
    }

    fn pick(&self, files: bool, chosen: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()> {
        system::pick(&self.0.window, files, chosen)
    }

    fn hide(&self) {
        self.0.window.set_visible(false);
    }

    fn open_link(&self, url: &str) -> anyhow::Result<()> {
        system::open(url)
    }

    /// The page shows its form for an SSH target instead.
    fn add_computer(&self, _other: Option<sw8_client::OtherAddress>) {}

    fn reveals(&self) -> Option<&'static str> {
        Some(system::REVEAL)
    }

    fn reveal(&self, path: &std::path::Path) -> anyhow::Result<()> {
        system::reveal(path)
    }

    fn edits(&self) -> Option<&'static str> {
        // Once: the page asks at each change.
        static HERE: OnceLock<bool> = OnceLock::new();
        HERE.get_or_init(system::has_vs_code).then_some("Open in VS Code")
    }

    fn edit(&self, path: PathBuf, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        std::thread::spawn(move || done(system::vs_code(&path).map_err(|e| format!("{e:#}"))));
    }

    fn allow_notices(&self) {
        system::allow_notices(&self.0.proxy);
    }

    fn notify(&self, notice: client::SystemNotice) -> anyhow::Result<()> {
        system::notify(&self.0.proxy, &self.0.window, notice)
    }
}

fn run_in(view: &WebView, script: &str, done: Option<Done>) -> anyhow::Result<()> {
    match done {
        Some(done) => view.evaluate_script_with_callback(script, done)?,
        None => view.evaluate_script(script)?,
    }
    Ok(())
}

/// A view that stays on its first page: no other address, no new window, no download, and no menu of
/// the WebView itself.
fn local_only(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    // The first navigation brings the page. Its address differs between the systems.
    let page = RefCell::new(None::<String>);
    // For the sound of a call through ssh, which comes from a port of this computer. WebView2 wants the same
    // flags for every page of one data folder. The first two are wry's own, which it drops for these.
    #[cfg(windows)]
    let builder = wry::WebViewBuilderExtWindows::with_additional_browser_args(
        builder,
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=no-user-gesture-required --allow-loopback-in-peer-connection",
    );
    builder
        .with_initialization_script("addEventListener('contextmenu', (event) => event.preventDefault())")
        .with_navigation_handler(move |url| match &mut *page.borrow_mut() {
            // A frame of a panel shows a file of its project, see `partUrl`, or a page that the panel wrote into its
            // `srcdoc`. Nothing runs at a `partUrl`.
            Some(page) => {
                url == "about:srcdoc"
                    || url.strip_prefix(page.as_str()).is_some_and(|rest| rest.starts_with("part/"))
            }
            first => {
                *first = Some(url);
                true
            }
        })
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
}

fn whole(window: &Window) -> Rect {
    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
    Rect { position: LogicalPosition::new(0.0, 0.0).into(), size: size.into() }
}

fn bounds(area: Option<Area>) -> Rect {
    let Area { x, y, width, height } = area.unwrap_or(Area { x: 0.0, y: 0.0, width: 1.0, height: 1.0 });
    Rect { position: LogicalPosition::new(x, y).into(), size: LogicalSize::new(width, height).into() }
}
